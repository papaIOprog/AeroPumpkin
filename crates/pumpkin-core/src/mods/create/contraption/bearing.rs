//! Create's mechanical and windmill bearings.
//!
//! Turned by its network (or generating power from its sails for a windmill),
//! `MechanicalBearingBlockEntity` takes the contraption in front of it into a
//! `create:stationary_contraption` entity (`ControlledContraptionEntity`) and
//! turns it about the way it faces, until stopped or broken. `C:` is
//! `com.simibubi.create.content.contraptions.bearing`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::{BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use super::entity::ControlledContraptionEntity;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequencerInstructions,
};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

pub const BEARING: &str = "create:mechanical_bearing";
pub const WINDMILL_BEARING: &str = "create:windmill_bearing";
/// `getLazyTickRate`: every so many ticks the clients hear the angle the
/// contraption is at, which keeps client prediction in lockstep.
const SYNC_TICKS: u32 = 3;
/// `CKinetics.minimumWindmillSails`.
const MIN_WINDMILL_SAILS: i32 = 8;
/// `CKinetics.windmillSailsPerRPM`.
const WINDMILL_SAILS_PER_RPM: i32 = 8;
/// `CStress` default capacity of `create:windmill_bearing` (SU per RPM).
const WINDMILL_CAPACITY: f32 = 512.0;

/// `IControlContraption.RotationMode`, as the scroll option's index: what
/// the bearing does with its contraption when the network stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RotationMode {
    /// `ROTATE_PLACE`: the contraption is placed wherever it stopped.
    #[default]
    RotatePlace,
    /// `ROTATE_PLACE_RETURNED`: placed only back at the angle it was
    /// assembled at.
    RotatePlaceReturned,
    /// `ROTATE_NEVER_PLACE`: never placed; the bearing keeps hold of it.
    RotateNeverPlace,
}

impl RotationMode {
    const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::RotatePlaceReturned,
            2 => Self::RotateNeverPlace,
            _ => Self::RotatePlace,
        }
    }

    const fn index(self) -> i32 {
        match self {
            Self::RotatePlace => 0,
            Self::RotatePlaceReturned => 1,
            Self::RotateNeverPlace => 2,
        }
    }
}

/// `MechanicalBearingBlockEntity` and `WindmillBearingBlockEntity`.
pub struct MechanicalBearingBlockEntity {
    position: BlockPos,
    windmill: bool,
    kinetic: KineticCell,
    /// `angle`, in degrees.
    angle: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    re_activate: AtomicBool,
    mode: Mutex<RotationMode>,
    /// `movedContraption`: the `create:stationary_contraption` turned while running.
    contraption: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    /// `WindmillBearingBlockEntity.lastGeneratedSpeed`: the speed the windmill
    /// made when its rotation was last made again, kept for as long as its
    /// entity is away.
    last_generated_speed: Mutex<f32>,
    /// `lastException`, as its message.
    last_exception: Mutex<Option<String>>,
    /// `sequencedAngleLimit`: the degrees a sequenced gearshift up the line
    /// lets the bearing still turn, -1 without one.
    sequenced_angle_limit: Mutex<f64>,
    /// Ticks until the clients next hear the angle, as `lazyTick` tells it.
    sync_countdown: AtomicU32,
}

impl MechanicalBearingBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self::new_kind(position, false)
    }

    #[must_use]
    pub fn new_windmill(position: BlockPos) -> Self {
        Self::new_kind(position, true)
    }

    fn new_kind(position: BlockPos, windmill: bool) -> Self {
        Self {
            position,
            windmill,
            kinetic: Mutex::new(KineticData::default()),
            angle: Mutex::new(0.0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            re_activate: AtomicBool::new(false),
            mode: Mutex::new(RotationMode::RotatePlace),
            contraption: Mutex::new(None),
            last_generated_speed: Mutex::new(0.0),
            last_exception: Mutex::new(None),
            sequenced_angle_limit: Mutex::new(-1.0),
            sync_countdown: AtomicU32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read_kind(nbt, position, false)
    }

    #[must_use]
    pub fn read_windmill(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read_kind(nbt, position, true)
    }

    fn read_kind(nbt: &NbtCompound, position: BlockPos, windmill: bool) -> Self {
        let bearing = Self::new_kind(position, windmill);
        *bearing
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        *bearing
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("Angle").unwrap_or(0.0);
        *bearing
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            RotationMode::from_index(if windmill {
                nbt.get_int("ScrollValue").unwrap_or(0).clamp(0, 1)
            } else {
                nbt.get_int("ScrollValue").unwrap_or(0)
            });
        // A running bearing waits for its contraption, an entity that is
        // loaded with its chunk and finds the bearing again.
        bearing
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        if windmill && nbt.get_bool("QueueAssembly").unwrap_or(false) {
            bearing.assemble_next_tick.store(true, Ordering::Relaxed);
        }
        *bearing
            .last_generated_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("LastGenerated").unwrap_or(0.0);
        *bearing
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        *bearing
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_double("SequencedAngleLimit").unwrap_or(-1.0);
        bearing
    }

    /// `attach`: a contraption that found its bearing again is held and
    /// turned from here on.
    fn attach(&self, world: &Arc<World>, contraption: &Arc<ControlledContraptionEntity>) {
        if !matches!(
            contraption.kind(),
            super::entity::ContraptionKind::Bearing
                | super::entity::ContraptionKind::PropellerBearing
        ) {
            return;
        }
        let Some(facing) = self.facing(world) else {
            return;
        };
        let was_running = self.running();
        let anchor = self.position.offset(facing.to_offset());
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(contraption));
        contraption.set_position(anchor.0.to_f64());
        self.running.store(true, Ordering::Relaxed);
        if self.windmill && !was_running {
            // The pass has the windmill as making nothing so far: it looks again.
            self.update_generated_rotation(world);
        }
        self.tell(world);
    }

    /// `updateGeneratedRotation`: the network looks at the windmill again,
    /// which keeps the speed it makes now for while its entity is away.
    fn update_generated_rotation(&self, world: &Arc<World>) {
        let speed = self.windmill_speed();
        *self
            .last_generated_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = speed;
        self.request_reactivation();
        world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attend(self.position);
    }

    fn angle(&self) -> f32 {
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `isRunning`.
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn mode(&self) -> RotationMode {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn contraption(&self) -> Option<Arc<ControlledContraptionEntity>> {
        self.contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The `create:stationary_contraption` this bearing turns, while it
    /// runs.
    #[must_use]
    pub fn held_contraption(&self) -> Option<Arc<ControlledContraptionEntity>> {
        self.contraption()
    }

    fn facing(&self, world: &Arc<World>) -> Option<BlockDirection> {
        super::facing_of(world.get_block_state_id(&self.position))
    }

    /// `WindmillBearingBlockEntity.getGeneratedSpeed`.
    fn windmill_speed(&self) -> f32 {
        if !self.windmill || !self.running() {
            return 0.0;
        }
        let Some(contraption) = self.contraption() else {
            return *self
                .last_generated_speed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        };
        let rpm = (contraption.sail_blocks() / WINDMILL_SAILS_PER_RPM).clamp(1, 16) as f32;
        let sign = if self.mode().index() == 0 { 1.0 } else { -1.0 };
        rpm * sign
    }

    /// `getAngularSpeed`: `convertToAngular(speed)` in degrees per tick.
    fn angular_speed(&self, world: &Arc<World>) -> f32 {
        let speed = if self.windmill {
            self.windmill_speed()
        } else {
            kinetics::data_at(world, &self.position).map_or(0.0, |data| {
                if data.over_stressed { 0.0 } else { data.speed }
            })
        };
        speed * 360.0 / 60.0 / 20.0
    }

    /// `isNearInitialAngle`.
    const fn near_initial_angle(angle: f32) -> bool {
        angle.abs() < 22.5 || angle.abs() > 337.5
    }

    /// `onStall`: tells clients immediately when an actor stalls the contraption.
    pub(super) fn on_stall(&self, world: &Arc<World>) {
        self.tell(world);
    }

    /// `assemble`: gathers the contraption in front of the bearing and spawns
    /// a `create:stationary_contraption` entity.
    fn assemble(&self, world: &Arc<World>) {
        let Some(facing) = self.facing(world) else {
            return;
        };
        let anchor = self.position.offset(facing.to_offset());
        let min_sails = if self.windmill { MIN_WINDMILL_SAILS } else { 0 };
        let assembled =
            super::gather::search(world, anchor.0, self.position.0).and_then(|gathered| {
                gathered.map_or(Ok(None), |gathered| {
                    ControlledContraptionEntity::assemble(
                        world,
                        self.position,
                        anchor,
                        facing,
                        &gathered,
                        min_sails,
                    )
                })
            });
        let exception = match assembled {
            Ok(Some(entity)) => {
                *self
                    .contraption
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(entity);
                None
            }
            Ok(None) => None,
            Err(message) => Some(message),
        };
        let failed = exception.is_some() || self.contraption().is_none();
        *self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = exception;
        if failed {
            self.tell(world);
            return;
        }
        play_named_sound(
            world,
            "create:contraption_assemble",
            pumpkin_data::sound::SoundCategory::Blocks,
            &self.position.0.to_f64(),
            1.0,
            1.0,
            None,
        );
        self.running.store(true, Ordering::Relaxed);
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        if self.windmill {
            self.update_generated_rotation(world);
        }
        self.tell(world);
    }

    /// `disassemble`: immediately snaps and places the contraption into the
    /// world and removes its entity.
    fn disassemble(&self, world: &Arc<World>) {
        let contraption = self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if !self.running() && contraption.is_none() {
            return;
        }
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        *self
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = -1.0;
        if let Some(entity) = contraption {
            entity.disassemble(world);
            play_named_sound(
                world,
                "create:contraption_disassemble",
                pumpkin_data::sound::SoundCategory::Blocks,
                &self.position.0.to_f64(),
                1.0,
                1.0,
                None,
            );
        }
        self.running.store(false, Ordering::Relaxed);
        self.assemble_next_tick.store(false, Ordering::Relaxed);
        if self.windmill {
            self.update_generated_rotation(world);
        }
        self.tell(world);
    }

    /// `applyRotation`: pushes our angle and axis onto the contraption entity.
    fn apply_rotation(&self, world: &Arc<World>, contraption: &ControlledContraptionEntity) {
        contraption.set_angle(self.angle());
        if let Some(facing) = self.facing(world) {
            contraption.set_rotation_axis(facing.to_axis());
        }
    }

    /// `sendData`: the clients hear the bearing's state.
    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

/// The bearing at `position`, if there is one.
fn bearing_at(world: &Arc<World>, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    world.get_block_entity(position).filter(|entity| {
        entity
            .as_any()
            .downcast_ref::<MechanicalBearingBlockEntity>()
            .is_some()
    })
}

fn bearing_of(entity: &Arc<dyn BlockEntity>) -> Option<&MechanicalBearingBlockEntity> {
    entity.as_any().downcast_ref()
}

/// `MechanicalBearingBlockEntity.isAttachedTo`: the block entity is a
/// mechanical or windmill bearing and `contraption` is the one it turns.
pub(super) fn holds(entity: &dyn BlockEntity, contraption: &ControlledContraptionEntity) -> bool {
    if let Some(bearing) = entity
        .as_any()
        .downcast_ref::<MechanicalBearingBlockEntity>()
    {
        return bearing
            .held_contraption()
            .is_some_and(|held| std::ptr::eq(Arc::as_ptr(&held), std::ptr::from_ref(contraption)));
    }
    super::clockwork::holds(entity, contraption)
}

/// `IControlContraption`: a mechanical or windmill bearing, or a clockwork's.
pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<MechanicalBearingBlockEntity>()
        .is_some()
        || super::clockwork::is_controller(entity)
}

/// `IControlContraption.attach` for a bearing's or a clockwork's block entity.
pub(super) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<ControlledContraptionEntity>,
) {
    if let Some(bearing) = entity
        .as_any()
        .downcast_ref::<MechanicalBearingBlockEntity>()
    {
        bearing.attach(world, contraption);
    }
    super::clockwork::attach(world, entity, contraption);
}

impl KineticEntity for MechanicalBearingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn generated_speed(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        self.windmill_speed()
    }

    fn is_generator(&self) -> bool {
        self.windmill
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        if self.windmill {
            WINDMILL_CAPACITY
        } else {
            0.0
        }
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }

    /// `onSpeedChanged`: the bearing assembles or disassembles next tick,
    /// and reversing direction rounds the angle and resets actor stalls.
    fn speed_changed(&self, world: &Arc<World>, previous: f32) {
        if !self.windmill {
            self.assemble_next_tick.store(true, Ordering::Relaxed);
        }
        *self
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = -1.0;
        let data = kinetics::data_at(world, &self.position);
        let current = data.map_or(0.0, |data| data.speed);
        if let Some(contraption) = self.contraption()
            && previous != 0.0
            && previous.signum() != current.signum()
        {
            if !contraption.is_stalled() {
                let mut angle = self
                    .angle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *angle = angle.round();
                drop(angle);
                self.apply_rotation(world, &contraption);
            }
            contraption.stop(world);
        }
        // A sequenced gearshift's turn-angle step bounds the next turn.
        if let Some(sequence) = data.and_then(|data| data.sequence)
            && sequence.instruction == SequencerInstructions::TurnAngle
        {
            *self
                .sequenced_angle_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                sequence.effective_value(current);
        }
    }
}

impl BlockEntity for MechanicalBearingBlockEntity {
    /// `MechanicalBearingBlockEntity.tick` + `WindmillBearingBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        let attend = {
            let mut data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics::blocks::count_down(&mut data, reactivated)
        };
        if attend {
            // `GeneratingKineticBlockEntity.tick`: a windmill whose rotation
            // is made again keeps the speed it makes then.
            if reactivated && self.windmill {
                let speed = self.windmill_speed();
                *self
                    .last_generated_speed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = speed;
            }
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let stopped = !self.windmill
            && kinetics::data_at(world, &self.position)
                .is_none_or(|data| data.speed == 0.0 || data.over_stressed);
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            if self.running() {
                let can_disassemble = self.mode() == RotationMode::RotatePlace
                    || (Self::near_initial_angle(self.angle())
                        && self.mode() == RotationMode::RotatePlaceReturned);
                if stopped && (can_disassemble || self.contraption().is_none()) {
                    if let Some(contraption) = self.contraption() {
                        contraption.stop(world);
                    }
                    self.disassemble(world);
                    return;
                }
            } else if !stopped {
                self.assemble(world);
            }
        }
        if !self.running() {
            return;
        }
        // A running bearing whose entity is gone for the moment, unloaded
        // with its chunk, keeps turning until the entity is back.
        if self
            .contraption()
            .is_some_and(|contraption| contraption.get_entity().is_removed())
        {
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        let held = self.contraption();
        if held
            .as_ref()
            .is_none_or(|contraption| !contraption.is_stalled())
        {
            let mut angular_speed = self.angular_speed(world);
            let mut limit = self
                .sequenced_angle_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *limit >= 0.0 {
                angular_speed = f64::from(angular_speed).clamp(-*limit, *limit) as f32;
                *limit = (*limit - f64::from(angular_speed.abs())).max(0.0);
            }
            let mut angle = self
                .angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *angle = (*angle + angular_speed) % 360.0;
        }
        if let Some(contraption) = held {
            self.apply_rotation(world, &contraption);
        }
        // `lazyTick`: every 3 ticks clients hear our angle so prediction stays synced.
        if self.sync_countdown.fetch_add(1, Ordering::Relaxed) >= SYNC_TICKS - 1 {
            self.sync_countdown.store(0, Ordering::Relaxed);
            self.tell(world);
        }
    }

    /// `remove`: a bearing taken away places its contraption immediately.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disassemble(world);
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    /// `write`: `Running`, `Angle` and the movement mode, then the kinetics'.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Running", self.running());
        nbt.put_float("Angle", self.angle());
        let limit = *self
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if limit >= 0.0 {
            nbt.put_double("SequencedAngleLimit", limit);
        }
        nbt.put_int("ScrollValue", self.mode().index());
        let exc = self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        super::write_assembly_exception(nbt, exc.as_deref());
        if self.windmill {
            nbt.put_float(
                "LastGenerated",
                *self
                    .last_generated_speed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            nbt.put_bool(
                "QueueAssembly",
                self.assemble_next_tick.load(Ordering::Relaxed),
            );
        }
        kinetics::write_nbt(
            &self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            nbt,
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        if self.windmill {
            WINDMILL_BEARING
        } else {
            BEARING
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn use_bearing_with_item(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if wrench::is_wrench(args.item_stack) {
        let result = wrench::use_on(args);
        if result == BlockActionResult::Success
            && let Some(bearing) = bearing_at(args.world, args.position)
            && let Some(bearing) = bearing_of(&bearing)
        {
            bearing.disassemble(args.world);
        }
        return result;
    }
    if !args.player.may_build()
        || args.player.get_entity().is_sneaking()
        || !args.item_stack.is_empty()
    {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let Some(bearing) = bearing_at(args.world, args.position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let Some(bearing) = bearing_of(&bearing) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if bearing.running() {
        bearing.disassemble(args.world);
    } else {
        bearing.assemble_next_tick.store(true, Ordering::Relaxed);
    }
    BlockActionResult::Success
}

fn set_bearing_value(args: &SetValueSettingsArgs<'_>) {
    if args.behaviour != 0 {
        return;
    }
    let Some(bearing) = bearing_at(args.world, args.position) else {
        return;
    };
    let Some(bearing) = bearing_of(&bearing) else {
        return;
    };
    let value = if bearing.windmill {
        args.settings.value.clamp(0, 1)
    } else {
        args.settings.value
    };
    let mode = RotationMode::from_index(value);
    *bearing
        .mode
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    if bearing.windmill && bearing.running() {
        bearing.update_generated_rotation(args.world);
    }
    bearing.tell(args.world);
    feedback_sound(args.world, args.position);
}

/// Create's `MechanicalBearingBlock`.
pub struct MechanicalBearingBlock;

impl BlockMetadata for MechanicalBearingBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[BEARING])
    }
}

impl BlockBehaviour for MechanicalBearingBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        kinetics::blocks::directional_kinetic_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_bearing_with_item(&args)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        set_bearing_value(&args);
    }
}

/// Create's `WindmillBearingBlock`.
pub struct WindmillBearingBlock;

impl BlockMetadata for WindmillBearingBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[WINDMILL_BEARING])
    }
}

impl BlockBehaviour for WindmillBearingBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        kinetics::blocks::directional_kinetic_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_bearing_with_item(&args)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        set_bearing_value(&args);
    }
}
