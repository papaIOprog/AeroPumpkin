//! Create's kinetics: shafts, cogwheels and relays that turn together at
//! one speed, driven by generators and held back by stress.
//!
//! Every kinetic block entity keeps its [`KineticData`]; the networks the
//! blocks form are a world's [`Kinetics`]. The block side of the kinetics
//! and the propagation of speed are in [`rotation`]. `C:` is
//! `com.simibubi.create.content.kinetics`.

pub mod arm;
pub mod belt;
pub mod blocks;
pub mod breaking;
pub mod chain_conveyor;
pub mod crusher;
pub mod drill;
pub mod generators;
pub mod machines;
pub mod processing;
pub mod relays;
pub mod rotation;
pub mod saw;
pub mod turntable;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{BlockDirection, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use self::belt::TransportedItemStack;
use crate::block::entities::BlockEntity;
use crate::mods::create::logistics::funnel;
use crate::world::World;

/// `CKinetics.maxRotationSpeed`: the fastest anything may turn, in RPM;
/// a block that would be turned faster breaks.
pub const MAX_ROTATION_SPEED: f32 = 256.0;
/// `CKinetics.kineticValidationFrequency`: ticks between a block's
/// checking that what turns it is still there.
pub(crate) const VALIDATION_FREQUENCY: i32 = 60;
/// `RotationPropagator.MAX_FLICKER_SCORE`: a block whose speed changed
/// this often of late breaks rather than flip once more.
const MAX_FLICKER_SCORE: u32 = 128;
/// `GearshiftBlock.tick`'s re-attachment: a tick later, before all.
const REATTACH_DELAY: u8 = 1;

/// `KineticBlockEntity.convertToLinear`: blocks a tick per RPM.
pub(crate) const fn convert_to_linear(speed: f32) -> f32 {
    speed / 512.0
}

/// `KineticBlockEntity.convertToAngular`: degrees a tick per RPM.
pub(crate) const fn convert_to_angular(speed: f32) -> f32 {
    speed * 360.0 / 60.0 / 20.0
}

/// What a `KineticBlockEntity` remembers.
///
/// How fast it turns and where it gets that from, and what its network
/// gives and costs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KineticData {
    /// `speed`, in RPM; negative the other way round.
    pub speed: f32,
    /// `source`: the neighbour it gets its speed from.
    pub source: Option<BlockPos>,
    /// `network`: the id of the network it is in, the place of the
    /// generator that started it.
    pub network: Option<i64>,
    pub over_stressed: bool,
    pub capacity: f32,
    pub stress: f32,
    pub network_size: i32,
    pub last_stress: f32,
    pub last_capacity: f32,
    /// `sequenceContext`: what a sequenced gearshift up the line passes on.
    pub sequence: Option<SequenceContext>,
    /// `updateSpeed`: the block has yet to look for what turns it.
    pub update_speed: bool,
    pub network_dirty: bool,
    pub flicker_tally: u32,
    pub validation_countdown: i32,
    /// `validateKinetics` is due on the next pass.
    pub validate: bool,
    /// `initialize` has yet to join the block to its saved network.
    pub unjoined: bool,
    /// `detachKinetics` and `removeSource` are due on the next pass, before
    /// it looks for what turns the block again.
    pub detach_first: bool,
}

/// `C:transmission.sequencer.SequencerInstructions`: what one step of a
/// sequenced gearshift's programme does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequencerInstructions {
    /// `TURN_ANGLE`.
    TurnAngle,
    /// `TURN_DISTANCE`.
    TurnDistance,
    /// `DELAY`.
    Delay,
    /// `AWAIT`.
    Await,
    /// `END`.
    End,
}

impl SequencerInstructions {
    /// `needsPropagation`: the instructions whose value goes down the line.
    const fn needs_propagation(self) -> bool {
        matches!(self, Self::TurnAngle | Self::TurnDistance)
    }

    /// `NBTHelper.writeEnum`: the Java name.
    const fn nbt_name(self) -> &'static str {
        match self {
            Self::TurnAngle => "TURN_ANGLE",
            Self::TurnDistance => "TURN_DISTANCE",
            Self::Delay => "DELAY",
            Self::Await => "AWAIT",
            Self::End => "END",
        }
    }

    /// `NBTHelper.readEnum`.
    fn from_nbt_name(name: &str) -> Option<Self> {
        Some(match name {
            "TURN_ANGLE" => Self::TurnAngle,
            "TURN_DISTANCE" => Self::TurnDistance,
            "DELAY" => Self::Delay,
            "AWAIT" => Self::Await,
            "END" => Self::End,
            _ => return None,
        })
    }
}

/// What a sequenced gearshift passes down the line.
///
/// `SequencedGearshiftBlockEntity.SequenceContext`: the value of its step
/// by the speed it turned at, so that a bearing, a piston or a carriage
/// moves just that far at whatever speed it turns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SequenceContext {
    pub instruction: SequencerInstructions,
    pub relative_value: f64,
}

impl SequenceContext {
    /// `fromGearshift`: `None` for an instruction that does not propagate.
    #[must_use]
    pub fn from_gearshift(
        instruction: SequencerInstructions,
        kinetic_speed: f32,
        absolute_value: i32,
    ) -> Option<Self> {
        instruction.needs_propagation().then(|| Self {
            instruction,
            // Java divides an int by a float here.
            relative_value: if kinetic_speed == 0.0 {
                0.0
            } else {
                f64::from(absolute_value as f32 / kinetic_speed)
            },
        })
    }

    /// `getEffectiveValue`.
    #[must_use]
    pub fn effective_value(self, speed_at_target: f32) -> f64 {
        (self.relative_value * f64::from(speed_at_target)).abs()
    }
}

impl Default for KineticData {
    fn default() -> Self {
        Self {
            speed: 0.0,
            source: None,
            network: None,
            over_stressed: false,
            capacity: 0.0,
            stress: 0.0,
            network_size: 0,
            last_stress: 0.0,
            last_capacity: 0.0,
            sequence: None,
            update_speed: true,
            network_dirty: false,
            flicker_tally: 0,
            validation_countdown: 0,
            validate: false,
            unjoined: true,
            detach_first: false,
        }
    }
}

/// A block entity's [`KineticData`].
pub type KineticCell = Mutex<KineticData>;

impl KineticData {
    /// `KineticBlockEntity.getSpeed`: what the network gives, 0 while
    /// over-stressed.
    #[must_use]
    pub const fn effective_speed(&self) -> f32 {
        if self.over_stressed { 0.0 } else { self.speed }
    }
}

/// The speed a [`KineticCell`]'s block turns at, as `getSpeed` reads it.
pub fn cell_speed(cell: &KineticCell) -> f32 {
    cell.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .effective_speed()
}

/// What a block entity brings to the kinetics: `KineticBlockEntity`, and
/// for a generator `GeneratingKineticBlockEntity`.
pub trait KineticEntity: BlockEntity {
    fn kinetic(&self) -> &KineticCell;
    /// `getGeneratedSpeed`: the RPM the block makes itself, 0 for a plain
    /// shaft.
    fn generated_speed(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
    /// Whether this block is a `GeneratingKineticBlockEntity` (even when its
    /// current generated speed is 0).
    fn is_generator(&self) -> bool {
        false
    }
    /// Whether the block is a `DirectionalShaftHalvesBlockEntity`, whose
    /// shafts may turn at different speeds.
    fn halves(&self) -> bool {
        false
    }
    /// `getAxisModifier`: the factor the shaft on `face` turns at, for a
    /// block with halves that has, or is, a source.
    fn shaft_modifier(
        &self,
        _world: &Arc<World>,
        _entity: &Arc<dyn BlockEntity>,
        _face: BlockDirection,
    ) -> f32 {
        1.0
    }
    /// `calculateStressApplied`.
    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
    /// `calculateAddedStressCapacity`.
    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
    /// `GeneratingKineticBlockEntity.removeSource` on a generator: the
    /// block makes its own speed again.
    fn request_reactivation(&self) {}
    /// Whether `reActivateSource` is set, clearing it.
    fn take_reactivation(&self) -> bool {
        false
    }
    /// `onSpeedChanged`, for a block that acts on its speed.
    fn speed_changed(&self, _world: &Arc<World>, _previous: f32) {}
    /// The end of `updateFromNetwork`, for a block that shows what its
    /// network gives and costs.
    fn network_updated(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) {}
    /// `copySequenceContextFrom`: whether the block takes the sequence
    /// what turns it passes on, or keeps the one it set itself.
    fn copies_sequence(&self) -> bool {
        true
    }
    /// Simulated's `ExtraKinetics.getExtraKinetics`: the block's second
    /// kinetic cell, keyed by `extra_position`.
    fn extra_kinetics(&self) -> Option<Arc<dyn BlockEntity>> {
        None
    }
    /// How this cell's shafts and cogs lie when not by its block's name: the
    /// `getExtraKineticsRotationConfiguration` of an `ExtraKinetics` block's
    /// second cell.
    fn cell_rotation(&self, _state: BlockStateId) -> Option<rotation::Rotation> {
        None
    }
    /// `ExtraKinetics.shouldConnectExtraKinetics`: whether a block's two
    /// cells turn each other.
    fn connects_extra(&self) -> bool {
        false
    }
    /// `propagateRotationTo` from this cell to the other cell of its
    /// `ExtraKinetics` block; `None` for any other pair.
    fn propagate_to_extra(
        &self,
        _world: &Arc<World>,
        _entity: &Arc<dyn BlockEntity>,
        _to: &Arc<dyn BlockEntity>,
    ) -> Option<f32> {
        None
    }
    /// `addPropagationLocations` with `isCustomConnection`: other kinetic
    /// cells this one turns or is turned by, wherever they are parked, as
    /// a swivel bearing and its plate are.
    fn linked_cells(&self) -> Vec<BlockPos> {
        Vec::new()
    }
    /// `propagateRotationTo` towards a cell of [`Self::linked_cells`], which
    /// turn each other whatever lies between them; `None` for any other.
    fn link_modifier(&self, _to: &Arc<dyn BlockEntity>) -> Option<f32> {
        None
    }
}

/// `BeltProcessingBehaviour.ProcessingResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Processing {
    Pass,
    Hold,
    Remove,
}

/// `TransportedItemStackHandlerBehaviour.TransportedResult`.
pub enum TransportedResult {
    /// Leave the stack alone.
    DoNothing,
    /// Remove the stack with nothing in its place.
    Remove,
    /// Replace the stack with `outputs` and, optionally, a `held` remainder
    /// that stays at the centre for the next pass.
    Convert {
        outputs: Vec<TransportedItemStack>,
        held: Option<TransportedItemStack>,
    },
}

impl TransportedResult {
    /// `didntChangeFrom`.
    pub(crate) fn unchanged(&self, before: &ItemStack) -> bool {
        match self {
            Self::DoNothing => true,
            Self::Remove => false,
            Self::Convert { outputs, held } => {
                held.is_none()
                    && outputs.len() == 1
                    && ItemStack::are_equal(&outputs[0].stack, before)
            }
        }
    }
}

/// `BeltProcessingBehaviour`: a block entity two above a belt segment or a
/// depot, as the press, the deployer and the spout have it, that holds and
/// works on the stack that comes under it.
pub trait BeltProcessor: Send + Sync {
    /// `handleReceivedItem`, as a stack reaches the segment's centre or
    /// settles on a depot.
    fn received(
        &self,
        world: &Arc<World>,
        item: &mut TransportedItemStack,
        space: &BlockPos,
    ) -> (Processing, TransportedResult);

    /// `handleHeldItem`, each tick while the stack is held.
    fn held(
        &self,
        world: &Arc<World>,
        item: &mut TransportedItemStack,
        space: &BlockPos,
    ) -> (Processing, TransportedResult);
}

/// `BeltProcessingBehaviour.isBlocked`: a solid block between the belt/depot
/// and the machine stops new items from entering processing.
pub fn is_processing_blocked(world: &World, space: &BlockPos) -> bool {
    let above = space.up();
    let state_id = world.get_block_state_id(&above);
    if funnel::funnel_facing(state_id).is_some() {
        return false;
    }
    world
        .get_block_state(&above)
        .get_block_collision_shapes()
        .next()
        .is_some()
}

/// The processor two above the belt segment or depot at `position`.
pub fn processor_above(world: &World, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    let entity = world.get_block_entity(&position.up().up())?;
    entity.belt_processor()?;
    Some(entity)
}

/// The kinetic block entity behind `entity`, if it is one.
/// What gives a block entity its kinetic behaviour, by its Rust type;
/// `None` for a block entity that is not kinetic.
#[expect(clippy::too_many_lines)]
pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&dyn KineticEntity> {
    let any = entity.as_any();
    if let Some(relay) = any.downcast_ref::<blocks::KineticBlockEntity>() {
        return Some(relay);
    }
    if let Some(breaking) = any.downcast_ref::<breaking::BreakingBlockEntity>() {
        return Some(breaking);
    }
    if let Some(belt) = any.downcast_ref::<belt::BeltBlockEntity>() {
        return Some(belt);
    }
    if let Some(engine) =
        any.downcast_ref::<crate::mods::simulated::portable_engine::PortableEngineBlockEntity>()
    {
        return Some(engine);
    }
    if let Some(spring) =
        any.downcast_ref::<crate::mods::simulated::torsion_spring::TorsionSpringBlockEntity>()
    {
        return Some(spring);
    }
    if let Some(output) =
        any.downcast_ref::<crate::mods::simulated::torsion_spring::TorsionOutput>()
    {
        return Some(output);
    }
    if let Some(transmission) = any.downcast_ref::<
        crate::mods::simulated::analog_transmission::AnalogTransmissionBlockEntity,
    >() {
        return Some(transmission);
    }
    if let Some(cogwheel) =
        any.downcast_ref::<crate::mods::simulated::analog_transmission::AnalogCogwheel>()
    {
        return Some(cogwheel);
    }
    if let Some(bearing) =
        any.downcast_ref::<crate::mods::simulated::swivel_bearing::SwivelBearingBlockEntity>()
    {
        return Some(bearing);
    }
    if let Some(cogwheel) = any.downcast_ref::<crate::mods::simulated::swivel_bearing::SwivelCog>()
    {
        return Some(cogwheel);
    }
    if let Some(plate) =
        any.downcast_ref::<crate::mods::simulated::swivel_bearing::SwivelPlateBlockEntity>()
    {
        return Some(plate);
    }
    if let Some(auger) = any.downcast_ref::<crate::mods::simulated::auger::AugerShaftBlockEntity>()
    {
        return Some(auger);
    }
    if let Some(wheel) =
        any.downcast_ref::<crate::mods::simulated::steering_wheel::SteeringWheelBlockEntity>()
    {
        return Some(wheel);
    }
    if let Some(winch) = any.downcast_ref::<crate::mods::simulated::rope::RopeWinchBlockEntity>() {
        return Some(winch);
    }
    if let Some(borehead) =
        any.downcast_ref::<crate::mods::offroad::borehead::BoreheadBearingBlockEntity>()
    {
        return Some(borehead);
    }
    if let Some(wheel_mount) =
        any.downcast_ref::<crate::mods::offroad::wheel_mount::WheelMountBlockEntity>()
    {
        return Some(wheel_mount);
    }
    if let Some(cannon) = any.downcast_ref::<
        crate::mods::aeronautics::mounted_potato_cannon::MountedPotatoCannonBlockEntity,
    >() {
        return Some(cannon);
    }
    if let Some(wheel) = any.downcast_ref::<crusher::CrushingWheelBlockEntity>() {
        return Some(wheel);
    }
    if let Some(bearing) =
        any.downcast_ref::<super::contraption::bearing::MechanicalBearingBlockEntity>()
    {
        return Some(bearing);
    }
    if let Some(clockwork) =
        any.downcast_ref::<super::contraption::clockwork::ClockworkBearingBlockEntity>()
    {
        return Some(clockwork);
    }
    if let Some(propeller) =
        any.downcast_ref::<super::contraption::propeller::PropellerBlockEntity>()
    {
        return Some(propeller);
    }
    if let Some(bearing) =
        any.downcast_ref::<super::contraption::propeller::PropellerBearingBlockEntity>()
    {
        return Some(bearing);
    }
    if let Some(pulley) =
        any.downcast_ref::<super::contraption::elevator::ElevatorPulleyBlockEntity>()
    {
        return Some(pulley);
    }
    if let Some(piston) =
        any.downcast_ref::<super::contraption::piston::MechanicalPistonBlockEntity>()
    {
        return Some(piston);
    }
    if let Some(pulley) = any.downcast_ref::<super::contraption::pulley::PulleyBlockEntity>() {
        return Some(pulley);
    }
    if let Some(shaft) = any.downcast_ref::<super::contraption::gantry::GantryShaftBlockEntity>() {
        return Some(shaft);
    }
    if let Some(carriage) =
        any.downcast_ref::<super::contraption::gantry::GantryCarriageBlockEntity>()
    {
        return Some(carriage);
    }
    if let Some(ejector) = any.downcast_ref::<super::logistics::ejector::EjectorBlockEntity>() {
        return Some(ejector);
    }
    // Fluid & steam kinetic blocks.
    if let Some(pump) = any.downcast_ref::<super::fluids::pipe::PumpBlockEntity>() {
        return Some(pump);
    }
    if let Some(valve) = any.downcast_ref::<super::fluids::pipe::FluidValveBlockEntity>() {
        return Some(valve);
    }
    if let Some(hose) = any.downcast_ref::<super::fluids::hose_pulley::HosePulleyBlockEntity>() {
        return Some(hose);
    }
    if let Some(shaft) = any.downcast_ref::<super::fluids::steam::PoweredShaftBlockEntity>() {
        return Some(shaft);
    }
    if let Some(flywheel) = any.downcast_ref::<super::fluids::steam::FlywheelBlockEntity>() {
        return Some(flywheel);
    }
    if let Some(board) = any.downcast_ref::<super::displays::FlapDisplayBlockEntity>() {
        return Some(board);
    }
    if let Some(backtank) = any.downcast_ref::<super::equipment::BacktankBlockEntity>() {
        return Some(backtank);
    }
    if let Some(arm) = any.downcast_ref::<arm::ArmBlockEntity>() {
        return Some(arm);
    }
    if let Some(conveyor) = any.downcast_ref::<chain_conveyor::ChainConveyorBlockEntity>() {
        return Some(conveyor);
    }
    if let Some(crank) = any.downcast_ref::<generators::CrankBlockEntity>() {
        return Some(crank);
    }
    if let Some(wheel) = any.downcast_ref::<generators::WaterWheelBlockEntity>() {
        return Some(wheel);
    }
    if let Some(millstone) = any.downcast_ref::<machines::millstone::MillstoneBlockEntity>() {
        return Some(millstone);
    }
    if let Some(press) = any.downcast_ref::<machines::press::PressBlockEntity>() {
        return Some(press);
    }
    if let Some(mixer) = any.downcast_ref::<machines::mixer::MixerBlockEntity>() {
        return Some(mixer);
    }
    if let Some(fan) = any.downcast_ref::<machines::fan::EncasedFanBlockEntity>() {
        return Some(fan);
    }
    if let Some(deployer) = any.downcast_ref::<machines::deployer::DeployerBlockEntity>() {
        return Some(deployer);
    }
    if let Some(crafter) = any.downcast_ref::<machines::crafter::CrafterBlockEntity>() {
        return Some(crafter);
    }
    if let Some(clock) = any.downcast_ref::<machines::cuckoo::CuckooClockBlockEntity>() {
        return Some(clock);
    }
    any.downcast_ref::<blocks::CreativeMotorBlockEntity>()
        .map(|motor| motor as &dyn KineticEntity)
}

/// Simulated's `ExtraBlockPos`: an `ExtraKinetics` block's second cell is
/// keyed by its block's position lifted this far above the world.
const EXTRA_Y: i32 = 1 << 24;

/// The key of the second cell of the `ExtraKinetics` block at `position`.
#[must_use]
pub(crate) fn extra_position(position: &BlockPos) -> BlockPos {
    BlockPos(position.0 + Vector3::new(0, EXTRA_Y, 0))
}

/// Whether `position` keys an `ExtraKinetics` block's second cell.
#[must_use]
pub(crate) const fn is_extra(position: &BlockPos) -> bool {
    position.0.y >= EXTRA_Y
}

/// The block a kinetic cell's key stands for: itself, or for a second cell
/// the block it is part of.
#[must_use]
pub(crate) fn plain_position(position: &BlockPos) -> BlockPos {
    if is_extra(position) {
        BlockPos(position.0 - Vector3::new(0, EXTRA_Y, 0))
    } else {
        *position
    }
}

/// The kinetic cell at `position`: a block entity's, or for an
/// `ExtraBlockPos` the second cell of the block entity there.
#[must_use]
pub fn at(world: &Arc<World>, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    let entity = world.get_block_entity(&plain_position(position))?;
    let kinetic = of(&entity)?;
    if is_extra(position) {
        kinetic.extra_kinetics()
    } else {
        Some(entity)
    }
}

/// `sendData` for a kinetic cell: the block's own entity, whichever of its
/// cells changed, since a second cell has no block of its own.
pub(in crate::mods::create) fn sync(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    let position = entity.get_position();
    if is_extra(&position) {
        if let Some(block) = world.get_block_entity(&plain_position(&position)) {
            world.update_block_entity(&block);
        }
    } else {
        world.update_block_entity(entity);
    }
}

/// The kinetics of a block entity known to be one of theirs.
#[expect(clippy::unreachable, reason = "only kinetic block entities reach here")]
fn kinetic(entity: &Arc<dyn BlockEntity>) -> &dyn KineticEntity {
    of(entity).unwrap_or_else(|| unreachable!("kinetic block entity"))
}

fn lock(entity: &Arc<dyn BlockEntity>) -> MutexGuard<'_, KineticData> {
    kinetic(entity)
        .kinetic()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What the block remembers.
#[must_use]
pub fn data(entity: &Arc<dyn BlockEntity>) -> KineticData {
    *lock(entity)
}

fn edit(entity: &Arc<dyn BlockEntity>, change: impl FnOnce(&mut KineticData)) {
    change(&mut lock(entity));
}

/// `getSpeed`: 0 while over-stressed, else the speed.
#[must_use]
pub fn speed(entity: &Arc<dyn BlockEntity>) -> Option<f32> {
    of(entity).map(|_| {
        let data = data(entity);
        if data.over_stressed { 0.0 } else { data.speed }
    })
}

/// `getTheoreticalSpeed`.
#[must_use]
pub fn theoretical_speed(entity: &Arc<dyn BlockEntity>) -> Option<f32> {
    of(entity).map(|_| data(entity).speed)
}

/// `isSource`.
#[must_use]
pub fn is_source(entity: &Arc<dyn BlockEntity>, world: &Arc<World>) -> bool {
    of(entity).is_some_and(|kinetic| kinetic.generated_speed(world, entity) != 0.0)
}

/// `updateFromNetwork`: what the network gives and costs, and whether the
/// block is over-stressed by it; the clients hear of a change.
fn update_from_network(
    world: &Arc<World>,
    entity: &Arc<dyn BlockEntity>,
    capacity: f32,
    stress: f32,
    size: i32,
) {
    if of(entity).is_none() {
        return;
    }
    let previous = speed(entity).unwrap_or(0.0);
    let changed = {
        let mut data = lock(entity);
        data.network_dirty = false;
        data.capacity = capacity;
        data.stress = stress;
        data.network_size = size;
        let over_stressed = capacity < stress;
        let changed = over_stressed != data.over_stressed;
        data.over_stressed = over_stressed;
        changed
    };
    if let Some(kinetic) = of(entity) {
        kinetic.network_updated(world, entity);
    }
    if changed {
        on_speed_changed(world, entity, previous);
        sync(world, entity);
    }
}

/// `onSpeedChanged`: from or to a stop, or the other way round, counts
/// towards the flicker score.
pub(crate) fn on_speed_changed(world: &Arc<World>, entity: &Arc<dyn BlockEntity>, previous: f32) {
    let now = speed(entity).unwrap_or(0.0);
    let from_or_to_zero = (previous == 0.0) != (now == 0.0);
    let swap = !from_or_to_zero && previous.signum() != now.signum();
    if from_or_to_zero || swap {
        edit(entity, |data| data.flicker_tally += 5);
    }
    if let Some(kinetic) = of(entity) {
        kinetic.speed_changed(world, previous);
    }
}

/// `setSpeed`.
pub(crate) fn set_speed(entity: &Arc<dyn BlockEntity>, speed: f32) {
    edit(entity, |data| data.speed = speed);
}

/// `setSource`: the block takes `source` as what turns it, and with it a
/// network.
pub(crate) fn set_source(world: &Arc<World>, entity: &Arc<dyn BlockEntity>, source: &BlockPos) {
    let Some(kinetic) = of(entity) else {
        return;
    };
    let source_network = at(world, source).and_then(|source| {
        of(&source).map(|_| {
            let data = data(&source);
            (data.network, speed(&source).unwrap_or(0.0), data.sequence)
        })
    });
    let Some((network, source_speed, sequence)) = source_network else {
        remove_source(world, entity);
        return;
    };
    let copies_sequence = kinetic.copies_sequence();
    edit(entity, |data| {
        data.source = Some(*source);
        if copies_sequence {
            data.sequence = sequence;
        }
    });
    set_network(world, entity, network);
    // `GeneratingKineticBlockEntity.setSource`: driven by a generator at
    // least as fast as itself, a generator stops asking to make its own
    // speed.
    if source_speed.abs() >= kinetic.generated_speed(world, entity).abs() {
        kinetic.take_reactivation();
    }
}

/// `removeSource`.
pub(crate) fn remove_source(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    let Some(kinetic) = of(entity) else {
        return;
    };
    let previous = speed(entity).unwrap_or(0.0);
    let had_source = data(entity).source.is_some();
    if had_source && is_source(entity, world) {
        kinetic.request_reactivation();
    }
    edit(entity, |data| {
        data.speed = 0.0;
        data.source = None;
        data.sequence = None;
    });
    set_network(world, entity, None);
    on_speed_changed(world, entity, previous);
}

/// `SpeedControllerBlockEntity.updateTargetRotation`: the block leaves its
/// network, forgets what turned it, and looks for what turns it again.
pub(crate) fn reattach(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    if let Some(network) = data(entity).network {
        world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_member(world, entity, network);
    }
    detach(world, &entity.get_position());
    remove_source(world, entity);
    attach(world, &entity.get_position());
}

/// `setNetwork`: the block leaves its old network and joins the new.
fn set_network(world: &Arc<World>, entity: &Arc<dyn BlockEntity>, network: Option<i64>) {
    if of(entity).is_none() {
        return;
    }
    let old = data(entity).network;
    if old == network {
        return;
    }
    edit(entity, |data| data.network = network);
    world
        .kinetics
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .moved(world, entity, old, network);
}

/// `KineticBlock.updateIndirectNeighbourShapes` for a block whose state
/// was just set, placed or put back by a move: its kinetics are cleared,
/// and it looks for what turns it on the next tick.
pub fn reset(world: &World, position: &BlockPos) {
    let Some(entity) = world
        .get_block_entity(position)
        .filter(|entity| of(entity).is_some())
    else {
        return;
    };
    if let Some(belt) = entity.as_any().downcast_ref::<belt::BeltBlockEntity>() {
        belt.clear_chain();
    }
    edit(&entity, |data| {
        data.speed = 0.0;
        data.source = None;
        data.network = None;
        data.over_stressed = false;
        data.capacity = 0.0;
        data.stress = 0.0;
        data.last_stress = 0.0;
        data.last_capacity = 0.0;
        data.update_speed = true;
        data.unjoined = true;
    });
    // Simulated's `KineticBlockMixin`, at the tail of
    // `updateIndirectNeighbourShapes`: an `ExtraKinetics` block's second cell
    // goes the same way, and a generator makes its speed again.
    if let Some(extra) = of(&entity).and_then(KineticEntity::extra_kinetics) {
        edit(&extra, |data| {
            data.speed = 0.0;
            data.source = None;
            data.network = None;
            data.update_speed = true;
            data.unjoined = true;
        });
        if let Some(kinetic) = of(&extra)
            && kinetic.is_generator()
        {
            kinetic.request_reactivation();
        }
    }
}

/// `attachKinetics`: the block stops waiting for the pass and is looked at
/// now, as `initBelt` has a new chain attach directly.
pub fn attach_now(world: &Arc<World>, position: &BlockPos) {
    if let Some(entity) = at(world, position) {
        edit(&entity, |data| data.update_speed = false);
    }
    attach(world, position);
}

/// `KineticBlock.updateIndirectNeighbourShapes`: a kinetic block whose
/// state was set to one it does not turn the same way by forgets what
/// turned it, and looks for it again on the next tick.
pub fn state_changed(
    world: &Arc<World>,
    position: &BlockPos,
    from: BlockStateId,
    to: BlockStateId,
) {
    if rotation::kinetically_equivalent(from, to) {
        return;
    }
    let Some(entity) = at(world, position) else {
        return;
    };
    edit(&entity, |data| {
        data.speed = 0.0;
        data.source = None;
        data.network = None;
        data.over_stressed = false;
        data.capacity = 0.0;
        data.stress = 0.0;
        data.last_stress = 0.0;
        data.last_capacity = 0.0;
        data.update_speed = true;
    });
}

/// `attachKinetics`: `RotationPropagator.handleAdded`.
pub fn attach(world: &Arc<World>, position: &BlockPos) {
    if world.level.is_chunk_loaded(&position.chunk_position()) {
        rotation::propagate_new_source(world, position);
    }
}

/// `detachKinetics`: `RotationPropagator.handleRemoved`. The block at
/// `position` is about to stop turning, as far as its neighbours are
/// concerned: those it turned look elsewhere.
pub fn detach(world: &Arc<World>, position: &BlockPos) {
    if data_at(world, position).is_some_and(|data| data.speed != 0.0) {
        missing_sources(world, position);
    }
}

/// `handleRemoved`'s second half: the neighbours that took their speed from
/// `gone` look for another source.
fn missing_sources(world: &Arc<World>, gone: &BlockPos) {
    let neighbours = at(world, gone).map_or_else(
        || rotation::potential_neighbours(world, gone),
        |entity| rotation::neighbour_positions(world, &entity),
    );
    for neighbour in neighbours {
        if let Some(entity) = at(world, &neighbour)
            && data(&entity).source == Some(*gone)
        {
            rotation::propagate_missing_source(world, &neighbour);
        }
    }
}

/// What the kinetic block entity at `position` remembers; `None` without one.
pub(crate) fn data_at(world: &Arc<World>, position: &BlockPos) -> Option<KineticData> {
    at(world, position).map(|entity| data(&entity))
}

/// `KineticBlockEntity.remove`, when the block goes or its kind changes.
pub fn removed(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    let position = entity.get_position();
    if let Some(network) = data(entity).network {
        world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_member(world, entity, network);
    }
    detach(world, &position);
}

/// What the kinetic pass has yet to do for one cell.
struct Marked {
    position: BlockPos,
    entity: Arc<dyn BlockEntity>,
    attach_now: bool,
    validate: bool,
    dirty: bool,
    reactivate: bool,
    unjoined: bool,
}

/// `KineticBlockEntity.tick`, the server's part, for every kinetic block
/// the last pass marked.
///
/// It looks for what turns it when it has yet to, checks its source now and
/// then, and brings its network's numbers up to date. Runs in one pass
/// after the block entities' own ticks, which only mark, as a level ticks
/// them in order. What is to leave its network goes before anything looks
/// for what turns it, so the two cells of an `ExtraKinetics` block are both
/// off their networks before either comes back.
pub fn tick(world: &Arc<World>) {
    let mut attention = std::mem::take(
        &mut world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attention,
    );
    attention.sort_unstable_by_key(|position| (position.as_long(), is_extra(position)));
    attention.dedup();
    let mut marked = Vec::with_capacity(attention.len());
    for position in attention {
        let Some(entity) = at(world, &position) else {
            continue;
        };
        let Some(kinetic) = of(&entity) else {
            continue;
        };
        let (detach_now, attach_now, validate, dirty, reactivate, unjoined) = {
            let mut data = lock(&entity);
            let detach_now = data.detach_first;
            data.detach_first = false;
            let attach_now = data.update_speed;
            data.update_speed = false;
            let validate = data.validate;
            data.validate = false;
            let reactivate = kinetic.take_reactivation();
            (
                detach_now,
                attach_now,
                validate,
                data.network_dirty,
                reactivate,
                data.unjoined,
            )
        };
        if detach_now {
            detach(world, &position);
            remove_source(world, &entity);
        }
        marked.push(Marked {
            position,
            entity,
            attach_now,
            validate,
            dirty,
            reactivate,
            unjoined,
        });
    }
    for Marked {
        position,
        entity,
        attach_now,
        validate,
        dirty,
        reactivate,
        unjoined,
    } in marked
    {
        if unjoined {
            initialize(world, &entity);
            edit(&entity, |data| data.unjoined = false);
        }
        if attach_now {
            attach(world, &position);
        }
        if validate {
            validate_kinetics(world, &entity);
        }
        if reactivate {
            update_generated_rotation(world, &entity);
        }
        if dirty && let Some(network) = data(&entity).network {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .update_network(world, network);
        }
    }
}

/// `validateKinetics`.
fn validate_kinetics(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    let data = data(entity);
    if let Some(source) = data.source {
        if data.network.is_none() {
            remove_source(world, entity);
        } else if world
            .level
            .is_chunk_loaded(&plain_position(&source).chunk_position())
        {
            let turned = at(world, &source)
                .is_some_and(|source| speed(&source).is_some_and(|speed| speed != 0.0));
            if !turned {
                remove_source(world, entity);
                detach(world, &entity.get_position());
            }
        }
    } else if data.speed != 0.0 && !is_source(entity, world) {
        set_speed(entity, 0.0);
    }
}

/// `GeneratingKineticBlockEntity.updateGeneratedRotation`.
pub(in crate::mods) fn update_generated_rotation(
    world: &Arc<World>,
    entity: &Arc<dyn BlockEntity>,
) {
    let Some(kinetic) = of(entity) else {
        return;
    };
    let generated = kinetic.generated_speed(world, entity);
    let previous = data(entity).speed;
    if previous != generated {
        apply_new_speed(world, entity, generated);
    }
    let data = data(entity);
    if let Some(network) = data.network
        && generated != 0.0
    {
        let capacity = kinetic.stress_capacity(world, entity);
        let impact = kinetic.stress_impact(world, entity);
        let mut kinetics = world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics.update_capacity_for(world, entity, network, capacity);
        kinetics.update_stress_for(world, entity, network, impact);
        kinetics.update_network(world, network);
    }
    on_speed_changed(world, entity, previous);
    sync(world, entity);
}

/// `GeneratingKineticBlockEntity.applyNewSpeed`.
fn apply_new_speed(world: &Arc<World>, entity: &Arc<dyn BlockEntity>, speed: f32) {
    let previous = data(entity).speed;
    let has_source = data(entity).source.is_some();
    let network = data(entity).network;
    if speed == 0.0 {
        if has_source && let Some(network) = network {
            let impact = kinetic(entity).stress_impact(world, entity);
            let mut kinetics = world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics.update_capacity_for(world, entity, network, 0.0);
            kinetics.update_stress_for(world, entity, network, impact);
        } else {
            detach_entity(world, entity);
            set_speed(entity, 0.0);
            set_network(world, entity, None);
        }
    } else if previous == 0.0 {
        set_speed(entity, speed);
        set_network(world, entity, Some(network_id(entity)));
        attach_entity(world, entity);
    } else if has_source {
        if previous.abs() >= speed.abs() {
            if previous.signum() != speed.signum() {
                world.break_block(
                    &plain_position(&entity.get_position()),
                    None,
                    BlockFlags::NOTIFY_ALL,
                );
            }
        } else {
            detach_entity(world, entity);
            set_speed(entity, speed);
            edit(entity, |data| data.source = None);
            set_network(world, entity, Some(network_id(entity)));
            attach_entity(world, entity);
        }
    } else {
        detach_entity(world, entity);
        set_speed(entity, speed);
        attach_entity(world, entity);
    }
}

/// `detachKinetics` for a block that stays: `handleRemoved` on it.
fn detach_entity(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    detach(world, &entity.get_position());
}

fn attach_entity(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    edit(entity, |data| data.update_speed = false);
    attach(world, &entity.get_position());
}

/// `GeneratingKineticBlockEntity.createNetworkId`.
pub(crate) fn network_id(entity: &Arc<dyn BlockEntity>) -> i64 {
    entity.get_position().as_long()
}

/// `KineticBlockEntity.switchToBlockState`: a state change that leaves the
/// block turning the same way keeps its speed; any other detaches it first.
pub fn switch_to_block_state(
    world: &Arc<World>,
    position: &BlockPos,
    state: pumpkin_data::BlockStateId,
) {
    let current = world.get_block_state_id(position);
    if current == state {
        return;
    }
    if let Some(entity) = at(world, position) {
        if !rotation::kinetically_equivalent(current, state) {
            if let Some(network) = data(&entity).network {
                world
                    .kinetics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove_member(world, &entity, network);
            }
            detach(world, position);
            remove_source(world, &entity);
            // `updateIndirectNeighbourShapes` on the state set: it looks
            // for what turns it again.
            edit(&entity, |data| data.update_speed = true);
        }
        if is_source(&entity, world) {
            kinetic(&entity).request_reactivation();
        }
    }
    world.set_block_state(position, state, BlockFlags::NOTIFY_ALL);
}

/// `GearshiftBlock.detachKinetics`: the block is detached, and when it is
/// to turn again, a tick later it looks for what turns it.
pub(in crate::mods) fn detach_for_a_moment(
    world: &Arc<World>,
    position: &BlockPos,
    block: &pumpkin_data::Block,
    reattach: bool,
) {
    detach(world, position);
    if reattach {
        world.schedule_block_tick(
            block,
            *position,
            REATTACH_DELAY,
            TickPriority::ExtremelyHigh,
        );
    }
}

/// `KineticBlockEntity.initialize`.
///
/// A block entity that loads into a network joins it without the unloaded
/// sums counting it twice; as `CreativeMotorBlockEntity.initialize` has a
/// generator, one that nothing drives faster than itself makes its own
/// speed.
pub fn initialize(world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
    if of(entity).is_none() {
        return;
    }
    let saved = data(entity);
    if let Some(network) = saved.network {
        world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join_loaded(world, entity, network, saved);
    }
    if kinetic(entity).is_generator() || is_source(entity, world) {
        let generated = kinetic(entity).generated_speed(world, entity);
        let now = data(entity);
        if now.source.is_none() || generated > now.speed {
            update_generated_rotation(world, entity);
        }
    }
}

/// The block's [`KineticData`] as NBT: `Speed`, `Source`, `Network` and
/// the rest, as the client and the chunk keep them.
pub fn write_nbt(data: &KineticData, nbt: &mut NbtCompound) {
    nbt.put_float("Speed", data.speed);
    if let Some(sequence) = data.sequence {
        let mut tag = NbtCompound::new();
        tag.put_string("Mode", sequence.instruction.nbt_name().to_owned());
        tag.put_double("Value", sequence.relative_value);
        nbt.put_compound("Sequence", tag);
    }
    if data.update_speed {
        nbt.put_bool("NeedsSpeedUpdate", true);
    }
    if let Some(source) = data.source {
        nbt.put(
            "Source",
            NbtTag::IntArray(vec![source.0.x, source.0.y, source.0.z]),
        );
        // Simulated's `KineticBlockEntityMixin`: whether what turns the
        // block is an `ExtraKinetics` block's second cell.
        nbt.put_bool("ConnectedToExtraKinetics", is_extra(&source));
    }
    if let Some(id) = data.network {
        let mut network = NbtCompound::new();
        network.put_long("Id", id);
        network.put_float("Stress", data.stress);
        network.put_float("Capacity", data.capacity);
        network.put_int("Size", data.network_size);
        if data.last_stress != 0.0 {
            network.put_float("AddedStress", data.last_stress);
        }
        if data.last_capacity != 0.0 {
            network.put_float("AddedCapacity", data.last_capacity);
        }
        nbt.put_compound("Network", network);
    }
}

/// The same, read back; `clearKineticInformation` first.
#[must_use]
pub fn read_nbt(nbt: &NbtCompound) -> KineticData {
    // Java `KineticBlockEntity.read` deliberately leaves `updateSpeed = true`
    // so loaded blocks still validate/attach on their first tick.
    let mut data = KineticData {
        update_speed: true,
        speed: nbt.get_float("Speed").unwrap_or(0.0),
        source: crate::mods::create::logistics::inventory::read_block_pos(nbt, "Source"),
        ..KineticData::default()
    };
    if let Some(tag) = nbt.get_compound("Sequence") {
        data.sequence = tag.get_string("Mode").and_then(|name| {
            SequencerInstructions::from_nbt_name(name).map(|instruction| SequenceContext {
                instruction,
                relative_value: tag.get_double("Value").unwrap_or(0.0),
            })
        });
    }
    if let Some(network) = nbt.get_compound("Network") {
        data.network = network.get_long("Id");
        data.stress = network.get_float("Stress").unwrap_or(0.0);
        data.capacity = network.get_float("Capacity").unwrap_or(0.0);
        data.network_size = network.get_int("Size").unwrap_or(0);
        data.last_stress = network.get_float("AddedStress").unwrap_or(0.0);
        data.last_capacity = network.get_float("AddedCapacity").unwrap_or(0.0);
        data.over_stressed = data.capacity < data.stress;
    }
    data
}

/// The networks of a world: `TorquePropagator.networks`, by the place of
/// the generator that started each; and the kinetic blocks the next tick
/// looks at.
#[derive(Default)]
pub struct Kinetics {
    networks: HashMap<i64, Network>,
    attention: Vec<BlockPos>,
}

impl Kinetics {
    /// `KineticBlockEntity.tick` from a block entity's own tick: the next
    /// pass looks at the block at `position`.
    pub fn attend(&mut self, position: BlockPos) {
        self.attention.push(position);
    }

    fn network(&mut self, id: i64) -> &mut Network {
        self.networks.entry(id).or_default()
    }

    /// `KineticBlockEntity.setNetwork`: out of the old network, into the
    /// new one.
    fn moved(
        &mut self,
        world: &Arc<World>,
        entity: &Arc<dyn BlockEntity>,
        old: Option<i64>,
        new: Option<i64>,
    ) {
        if let Some(old) = old {
            self.remove_member(world, entity, old);
        }
        if let Some(new) = new {
            self.network(new).initialized = true;
            self.add(world, entity, new);
        }
    }

    /// `KineticNetwork.add`.
    fn add(&mut self, world: &Arc<World>, entity: &Arc<dyn BlockEntity>, id: i64) {
        let position = entity.get_position();
        if self.network(id).members.contains_key(&position) {
            return;
        }
        let kinetic = kinetic(entity);
        let capacity = kinetic.stress_capacity(world, entity);
        let impact = kinetic.stress_impact(world, entity);
        let source = is_source(entity, world);
        let network = self.network(id);
        if source {
            network.sources.insert(position, capacity);
        }
        network.members.insert(position, impact);
        let (net_capacity, net_stress, size) = (network.capacity, network.stress, network.size());
        update_from_network(world, entity, net_capacity, net_stress, size);
        edit(entity, |data| {
            data.last_stress = impact;
            data.last_capacity = if source { capacity } else { 0.0 };
            data.network_dirty = true;
        });
    }

    /// `KineticNetwork.remove`.
    fn remove_member(&mut self, world: &Arc<World>, entity: &Arc<dyn BlockEntity>, id: i64) {
        let position = entity.get_position();
        let Some(network) = self.networks.get_mut(&id) else {
            return;
        };
        if !network.members.contains_key(&position) {
            return;
        }
        if is_source(entity, world) {
            network.sources.remove(&position);
        }
        network.members.remove(&position);
        let empty = network.members.is_empty();
        let next = network.members.keys().next().copied();
        if !empty
            && let Some(next) = next
            && let Some(member) = at(world, &next)
        {
            edit(&member, |data| data.network_dirty = true);
        }
        update_from_network(world, entity, 0.0, 0.0, 0);
        if empty {
            self.networks.remove(&id);
        }
    }

    /// `KineticNetwork.updateNetwork`.
    fn update_network(&mut self, world: &Arc<World>, id: i64) {
        let (stress, capacity) = {
            let Some(network) = self.networks.get_mut(&id) else {
                return;
            };
            (
                network.calculate_stress(world),
                network.calculate_capacity(world),
            )
        };
        let Some(network) = self.networks.get_mut(&id) else {
            return;
        };
        if network.stress != stress || network.capacity != capacity {
            network.stress = stress;
            network.capacity = capacity;
            network.sync(world);
        }
    }

    /// `KineticNetwork.updateCapacityFor` and `updateCapacity`.
    fn update_capacity_for(
        &mut self,
        world: &Arc<World>,
        entity: &Arc<dyn BlockEntity>,
        id: i64,
        capacity: f32,
    ) {
        edit(entity, |data| data.last_capacity = capacity);
        self.network(id)
            .sources
            .insert(entity.get_position(), capacity);
        self.update_network(world, id);
    }

    /// `KineticNetwork.updateStressFor` and `updateStress`.
    fn update_stress_for(
        &mut self,
        world: &Arc<World>,
        entity: &Arc<dyn BlockEntity>,
        id: i64,
        stress: f32,
    ) {
        edit(entity, |data| data.last_stress = stress);
        self.network(id)
            .members
            .insert(entity.get_position(), stress);
        self.update_network(world, id);
    }

    /// `KineticBlockEntity.initialize` into a loaded network:
    /// `initFromTE` once, then `addSilently`.
    fn join_loaded(
        &mut self,
        world: &Arc<World>,
        entity: &Arc<dyn BlockEntity>,
        id: i64,
        data: KineticData,
    ) {
        let kinetic = kinetic(entity);
        let generated = kinetic.generated_speed(world, entity);
        let impact = kinetic.stress_impact(world, entity);
        let capacity = kinetic.stress_capacity(world, entity);
        let source = is_source(entity, world);
        if !self.network(id).initialized {
            let network = self.network(id);
            network.unloaded_capacity = data.capacity;
            network.unloaded_stress = data.stress;
            network.unloaded_members = data.network_size;
            network.initialized = true;
        }
        let position = entity.get_position();
        let network = self.network(id);
        if !network.members.contains_key(&position) {
            if source {
                network.unloaded_capacity -= data.last_capacity * generated.abs();
                network.sources.insert(position, capacity);
            }
            network.unloaded_stress -= data.last_stress * data.speed.abs();
            network.members.insert(position, impact);
            network.unloaded_members = (network.unloaded_members - 1).max(0);
            network.unloaded_capacity = network.unloaded_capacity.max(0.0);
            network.unloaded_stress = network.unloaded_stress.max(0.0);
            edit(entity, |d| {
                d.last_stress = impact;
                d.last_capacity = if source { capacity } else { 0.0 };
            });
        }
        self.update_network(world, id);
    }
}

/// One network: the generators that turn it and the blocks they turn.
#[derive(Default)]
struct Network {
    sources: HashMap<BlockPos, f32>,
    members: HashMap<BlockPos, f32>,
    capacity: f32,
    stress: f32,
    unloaded_capacity: f32,
    unloaded_stress: f32,
    unloaded_members: i32,
    initialized: bool,
}

impl Network {
    /// `getSize`.
    fn size(&self) -> i32 {
        self.unloaded_members + self.members.len() as i32
    }

    /// `sync`.
    fn sync(&self, world: &Arc<World>) {
        for position in self.members.keys() {
            if let Some(member) = at(world, position) {
                update_from_network(world, &member, self.capacity, self.stress, self.size());
            }
        }
    }

    /// `calculateCapacity`: what the generators present give, by the speed
    /// they make, and what the unloaded ones left.
    fn calculate_capacity(&mut self, world: &Arc<World>) -> f32 {
        let mut present = 0.0;
        self.sources.retain(|position, capacity| {
            at(world, position).is_some_and(|source| {
                present += *capacity * generated_speed_of(&source, world).abs();
                true
            })
        });
        present + self.unloaded_capacity
    }

    /// `calculateStress`: what the members present cost, by the speed they
    /// turn at, and what the unloaded ones left.
    fn calculate_stress(&mut self, world: &Arc<World>) -> f32 {
        let mut present = 0.0;
        self.members.retain(|position, impact| {
            at(world, position).is_some_and(|member| {
                present += *impact * data(&member).speed.abs();
                true
            })
        });
        present + self.unloaded_stress
    }
}

fn generated_speed_of(entity: &Arc<dyn BlockEntity>, world: &Arc<World>) -> f32 {
    of(entity).map_or(0.0, |kinetic| kinetic.generated_speed(world, entity))
}
