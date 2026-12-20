//! Simulated's swivel bearing: a kinetic block that turns a plate.
//!
//! Turned from behind or by the cogwheel at its side, it assembles the
//! blocks in front of it into a plate sub-level hinged about the way it
//! faces, and turns that plate by its rotation; a bearing that locks holds
//! the plate where it is. The plate is the link block at the bearing's own
//! place in the new plot, kinetically one with the bearing wherever the two
//! are parked. The hinge is the physics' (`pumpkin_sublevel::Swivel`), fed
//! every tick from what the bearings here remember (`World::swivel_links`).
//! `S:` is `dev.simulated_team.simulated.content.blocks.swivel_bearing`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::BlockDirection;
use pumpkin_data::{Block, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use crate::block::blocks::redstone::best_neighbor_signal;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{flag, set_flag};
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequencerInstructions, rotation,
};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::glue::play_named_sound;
use crate::mods::simulated::directional_axis::facing;
use crate::mods::simulated::nav_table::FacingRotation;
use crate::world::World;
use crate::world::sublevel::sable::{conjugate, hamilton};

/// The block and its block entity type, as the clients name them.
pub const ENTITY: &str = "simulated:swivel_bearing";
const BLOCK: &str = "simulated:swivel_bearing";

/// The plate: the link block and its block entity type.
pub const PLATE_ENTITY: &str = "simulated:swivel_bearing_link_block";
pub const PLATE_BLOCK: &str = "simulated:swivel_bearing_link_block";

/// `getExtraKineticsSaveName`: the cogwheel cell's tag within the block's.
const COG_TAG: &str = "SwivelCog";

/// `SimBlockConfigs.maxSwivelBearingSpeed`: the most the cogwheel may turn
/// at, in RPM, before the plate is ground no faster.
const MAX_SPEED: f32 = 96.0;

/// `SimPhysics.swivelBearingStiffness` and `swivelBearingDamping`: the
/// locked hinge's servo, per unit of inertia.
const STIFFNESS: f32 = 1600.0;
const DAMPING: f32 = 40.0;
/// `SimPhysics.swivelBearingFriction`: how an unlocked hinge damps.
const FRICTION: f32 = 0.3;

/// How many bearings or plates are loaded; none means the tick has nothing
/// to do.
static LOADED: AtomicUsize = AtomicUsize::new(0);

/// Whether any swivel bearing or plate is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(Ordering::Relaxed) > 0
}

/// `LockingSetting`: when a bearing holds its plate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockingSetting {
    LockedAlways,
    LockedDefault,
    UnlockedDefault,
    UnlockedAlways,
}

impl LockingSetting {
    /// The `ScrollOptionBehaviour`'s value.
    const fn value(self) -> i32 {
        match self {
            Self::LockedAlways => 0,
            Self::LockedDefault => 1,
            Self::UnlockedDefault => 2,
            Self::UnlockedAlways => 3,
        }
    }

    const fn of(value: i32) -> Self {
        match value {
            0 => Self::LockedAlways,
            2 => Self::UnlockedDefault,
            3 => Self::UnlockedAlways,
            _ => Self::LockedDefault,
        }
    }

    /// `shouldLock`: locked by default, or unlocked by default until
    /// powered.
    const fn should_lock(self, signal: u8) -> bool {
        match self {
            Self::UnlockedAlways => false,
            Self::LockedAlways => true,
            Self::LockedDefault => signal == 0,
            Self::UnlockedDefault => signal > 0,
        }
    }
}

/// The servo of one tick: `updateServoCoefficients`'s motor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Servo {
    pub goal: f32,
    pub stiffness: f32,
    pub damping: f32,
}

struct SwivelData {
    /// `assembleNextTick`.
    assemble_next_tick: bool,
    /// `lastException`.
    last_exception: Option<String>,
    /// `lastTargetAngleDegrees` and `targetAngleDegrees`.
    last_target_angle: f64,
    target_angle: f64,
    /// `sequencedAngleLimit`, negative for none.
    sequenced_angle_limit: f64,
    /// `subLevelID`: the plate's sub-level.
    sub_level: Option<Uuid>,
    /// `swivelPlatePos`: the plate, where it is parked.
    plate_pos: Option<BlockPos>,
    /// The `ScrollOptionBehaviour`'s value.
    locking: LockingSetting,
    servo: Servo,
}

/// Simulated's `SwivelBearingBlockEntity`.
pub struct SwivelBearingBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<SwivelData>,
    /// `cogwheel`.
    cog: Arc<SwivelCog>,
}

impl SwivelBearingBlockEntity {
    /// A fresh bearing at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(SwivelData {
                assemble_next_tick: false,
                last_exception: None,
                last_target_angle: 0.0,
                target_angle: 0.0,
                sequenced_angle_limit: -1.0,
                sub_level: None,
                plate_pos: None,
                locking: LockingSetting::LockedDefault,
                servo: Servo {
                    goal: 0.0,
                    stiffness: 0.0,
                    damping: FRICTION,
                },
            }),
            cog: Arc::new(SwivelCog {
                position: kinetics::extra_position(&position),
                kinetic: Mutex::new(KineticData::default()),
                parent: position,
            }),
        }
    }

    /// The bearing behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    pub(in crate::mods::simulated) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let bearing = Self::new(position);
        {
            let mut data = bearing.lock();
            data.assemble_next_tick = false;
            data.target_angle = nbt.get_double("TargetAngle").unwrap_or(0.0);
            data.sequenced_angle_limit = sequenced_limit(nbt);
            data.sub_level = nbt.get_uuid("SubLevelID");
            data.plate_pos = nbt.get_compound("SwivelPlate").and_then(read_block_pos);
            data.locking = LockingSetting::of(nbt.get_int("ScrollValue").unwrap_or(1));
        };
        *bearing.lock_kinetic() = kinetics::read_nbt(nbt);
        if let Some(cog) = nbt.get_compound(COG_TAG) {
            *bearing.cog.lock_kinetic() = kinetics::read_nbt(cog);
        }
        bearing
    }

    fn lock(&self) -> MutexGuard<'_, SwivelData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The cogwheel, as the pass and the propagator see it.
    fn cog_entity(&self) -> Arc<dyn BlockEntity> {
        Arc::clone(&self.cog) as Arc<dyn BlockEntity>
    }

    /// `getPlatePos`.
    #[must_use]
    pub fn plate_position(&self) -> Option<BlockPos> {
        self.lock().plate_pos
    }

    /// `getSubLevelID`.
    #[must_use]
    pub fn sub_level(&self) -> Option<Uuid> {
        self.lock().sub_level
    }

    /// This tick's `updateServoCoefficients`.
    #[must_use]
    pub fn servo(&self) -> Servo {
        self.lock().servo
    }

    /// `tick`: assembles or lets go when asked, follows the signal into
    /// locking, and walks the target angle by the cogwheel's rotation.
    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(points) = facing(state) else {
            return;
        };
        let assembled = flag(state, "assembled");
        let asked = std::mem::take(&mut self.lock().assemble_next_tick);
        if asked {
            if assembled {
                self.disassemble(world, points);
            } else {
                self.assemble(world, points);
            }
        }

        // The signal decides whether the plate is held; on locking, the
        // target becomes the angle the plate stands at.
        let best = best_neighbor_signal(world, &self.position);
        let locking = self.lock().locking.should_lock(best);
        let state = world.get_block_state_id(&self.position);
        let locked = flag(state, "powered");
        if locking != locked
            && let Some(next) = set_flag(Block::from_state_id(state), state, "powered", locking)
        {
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            if locking {
                self.target_from_orientation(world, points);
            }
        }

        // The target angle walks by the cogwheel's rotation.
        let assembled = flag(state, "assembled");
        let mut angular = kinetics::convert_to_angular(
            kinetics::cell_speed(&self.cog.kinetic).clamp(-MAX_SPEED, MAX_SPEED),
        ) as f64;
        let update = assembled;
        {
            let mut data = self.lock();
            data.last_target_angle = data.target_angle;
            if data.sequenced_angle_limit >= 0.0 {
                angular = angular.clamp(-data.sequenced_angle_limit, data.sequenced_angle_limit);
                data.sequenced_angle_limit = (data.sequenced_angle_limit - angular.abs()).max(0.0);
            }
            if update {
                let offset = points.to_offset();
                if offset.x + offset.y + offset.z < 0 {
                    angular = -angular;
                }
                data.target_angle = (data.target_angle + angular).rem_euclid(360.0);
            }
            data.servo = if assembled && data.plate_pos.is_some() {
                if locking {
                    Servo {
                        goal: data.target_angle.to_radians() as f32,
                        stiffness: STIFFNESS,
                        damping: DAMPING,
                    }
                } else {
                    Servo {
                        goal: 0.0,
                        stiffness: 0.0,
                        damping: FRICTION,
                    }
                }
            } else {
                Servo {
                    goal: 0.0,
                    stiffness: 0.0,
                    damping: FRICTION,
                }
            };
        };
        for (cell, position) in [
            (&self.kinetic, self.position),
            (&self.cog.kinetic, self.cog.position),
        ] {
            if kinetics::blocks::count_down(
                &mut cell
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                false,
            ) {
                world
                    .kinetics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .attend(position);
            }
        }
    }

    /// `setTargetAngleFromCurrentOrientation`: the angle between the base
    /// and the plate about the bearing's axis, as the target.
    fn target_from_orientation(&self, world: &Arc<World>, points: BlockDirection) {
        let Some(plate_pos) = self.plate_position() else {
            return;
        };
        let Some(plate_points) = facing(world.get_block_state_id(&plate_pos)) else {
            return;
        };
        let framed = {
            let manager = world.lock_sublevels();
            let base = manager
                .sublevel_at(&self.position)
                .and_then(|id| manager.pose_of(id));
            let plate = self
                .sub_level()
                .and_then(|uuid| manager.id_of(uuid))
                .and_then(|id| manager.pose_of(id));
            (base, plate)
        };
        let (base, plate) = framed;
        let Some(plate) = plate else {
            return;
        };
        let base_orientation = base.map_or([0.0, 0.0, 0.0, 1.0], |pose| pose.orientation);
        // `(orientationA · blockA)* · (orientationB · blockB)`.
        let local = hamilton(
            conjugate(hamilton(base_orientation, points.get_rotation())),
            hamilton(plate.orientation, plate_points.get_rotation()),
        );
        let angle = -2.0
            * (-f64::from(local[1]))
                .atan2(f64::from(local[3]))
                .to_degrees();
        let mut data = self.lock();
        data.target_angle = angle;
        data.last_target_angle = angle;
    }

    /// `assemble`.
    fn assemble(&self, world: &Arc<World>, points: BlockDirection) {
        match world.assemble_swivel(self.position, points) {
            Ok((id, plate)) => {
                self.lock().last_exception = None;
                let uuid = world.lock_sublevels().uuid_of(id);
                let mut data = self.lock();
                data.sub_level = Some(uuid);
                data.plate_pos = Some(plate);
                drop(data);
                self.switch_assembled(world, true);
                if let Some(entity) = world.get_block_entity(&self.position) {
                    world.sync_swivel(&entity);
                }
            }
            Err(error) => {
                self.lock().last_exception = Some(error);
            }
        }
    }

    /// `disassemble`.
    fn disassemble(&self, world: &Arc<World>, points: BlockDirection) {
        let _ = points;
        let (plate_pos, sub_level) = {
            let data = self.lock();
            (data.plate_pos, data.sub_level)
        };
        let Some(plate_pos) = plate_pos else {
            self.switch_assembled(world, false);
            return;
        };
        let plate = {
            let manager = world.lock_sublevels();
            sub_level
                .and_then(|uuid| manager.id_of(uuid))
                .filter(|id| manager.has(*id))
        };
        // The plate goes first, without taking the bearing with it.
        if let Some(entity) = world.get_block_entity(&plate_pos)
            && let Some(plate) = SwivelPlateBlockEntity::of(&entity)
        {
            plate.set_assembling();
        }
        world.set_block_state(
            &plate_pos,
            Block::AIR.default_state.id,
            BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
        );
        let base = world.lock_sublevels().sublevel_at(&self.position);
        if plate == base {
            self.lock().last_exception = Some("same sub-level".to_owned());
            play_named_sound(
                world,
                "simulated:block.physics_assembler.fail",
                pumpkin_data::sound::SoundCategory::Blocks,
                &plate_pos.to_centered_f64(),
                1.0,
                1.0,
                None,
            );
        } else if let Some(plate) = plate {
            world.lay_swivel(plate, plate_pos, self.position);
        }
        {
            let mut data = self.lock();
            data.sub_level = None;
            data.plate_pos = None;
            data.target_angle = 0.0;
        };
        self.switch_assembled(world, false);
    }

    /// `setBlockAndUpdate` of the `assembled` flag.
    fn switch_assembled(&self, world: &Arc<World>, assembled: bool) {
        let state = world.get_block_state_id(&self.position);
        if let Some(next) = set_flag(Block::from_state_id(state), state, "assembled", assembled) {
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }
    }
}

impl Drop for SwivelBearingBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `sequencedAngleLimit`, absent or negative for none.
fn sequenced_limit(nbt: &NbtCompound) -> f64 {
    nbt.get_double("SequencedAngleLimit")
        .filter(|limit| *limit >= 0.0)
        .unwrap_or(-1.0)
}

/// `NbtUtils.writeBlockPos`: a compound of the three coordinates.
fn write_block_pos(nbt: &mut NbtCompound, position: &BlockPos) {
    nbt.put_int("X", position.0.x);
    nbt.put_int("Y", position.0.y);
    nbt.put_int("Z", position.0.z);
}

/// `NbtUtils.readBlockPos`.
fn read_block_pos(tag: &NbtCompound) -> Option<BlockPos> {
    Some(BlockPos::new(
        tag.get_int("X")?,
        tag.get_int("Y")?,
        tag.get_int("Z")?,
    ))
}

impl KineticEntity for SwivelBearingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn extra_kinetics(&self) -> Option<Arc<dyn BlockEntity>> {
        Some(self.cog_entity())
    }

    /// The passthrough shaft costs no stress.
    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }

    /// `addPropagationLocations`: the plate, wherever it is parked.
    fn linked_cells(&self) -> Vec<BlockPos> {
        self.lock().plate_pos.into_iter().collect()
    }

    /// `isCustomConnection` with the plate: one to one.
    fn link_modifier(&self, to: &Arc<dyn BlockEntity>) -> Option<f32> {
        (self.lock().plate_pos == Some(to.get_position())).then_some(1.0)
    }
}

impl BlockEntity for SwivelBearingBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_double("TargetAngle", data.target_angle);
        if let Some(id) = data.sub_level {
            nbt.put_uuid("SubLevelID", id);
        }
        if let Some(plate) = data.plate_pos {
            let mut tag = NbtCompound::new();
            write_block_pos(&mut tag, &plate);
            nbt.put_compound("SwivelPlate", tag);
        }
        if data.sequenced_angle_limit >= 0.0 {
            nbt.put_double("SequencedAngleLimit", data.sequenced_angle_limit);
        }
        nbt.put_int("ScrollValue", data.locking.value());
        drop(data);
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
        let mut cog = NbtCompound::new();
        kinetics::write_nbt(&self.cog.lock_kinetic(), &mut cog);
        nbt.put_compound(COG_TAG, cog);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `remove`: a bearing broken in the world takes its plate with it.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let (plate_pos, sub_level) = {
            let data = self.lock();
            (data.plate_pos, data.sub_level)
        };
        let Some(plate_pos) = plate_pos else {
            return;
        };
        // No plate to take: the sub-level is gone already.
        if sub_level.is_some()
            && !sub_level
                .and_then(|uuid| world.lock_sublevels().id_of(uuid))
                .is_some_and(|id| world.lock_sublevels().has(id))
        {
            return;
        }
        if Block::from_state_id(world.get_block_state_id(&plate_pos)).name == PLATE_BLOCK {
            if let Some(entity) = world.get_block_entity(&plate_pos)
                && let Some(plate) = SwivelPlateBlockEntity::of(&entity)
            {
                plate.set_assembling();
            }
            world.set_block_state(
                &plate_pos,
                Block::AIR.default_state.id,
                BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
            );
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `SwivelBearingCogwheelBlockEntity`: a small cogwheel about
/// the way the bearing faces, with no shafts, the bearing's second cell.
pub struct SwivelCog {
    position: BlockPos,
    kinetic: KineticCell,
    /// The bearing this cogwheel turns.
    parent: BlockPos,
}

impl KineticEntity for SwivelCog {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `EXTRA_COGWHEEL_CONFIG`.
    fn cell_rotation(&self, state: BlockStateId) -> Option<rotation::Rotation> {
        facing(state).map(|points| rotation::Rotation {
            axis: points.to_axis(),
            shafts: rotation::Shafts::None,
            cog: rotation::Cog::Small,
        })
    }

    /// `onSpeedChanged`: a turning cogwheel assembles the plate; the angle
    /// a sequencer allows is taken from the cogwheel's context.
    fn speed_changed(&self, world: &Arc<World>, _previous: f32) {
        let Some(entity) = world.get_block_entity(&self.parent) else {
            return;
        };
        let Some(bearing) = SwivelBearingBlockEntity::of(&entity) else {
            return;
        };
        let data = self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let limit = match data.sequence {
            Some(context) if context.instruction == SequencerInstructions::TurnAngle => {
                context.effective_value(data.speed)
            }
            _ => -1.0,
        };
        let turning = data.speed != 0.0;
        drop(data);
        let mut swivel = bearing.lock();
        swivel.sequenced_angle_limit = limit;
        if turning && !flag(world.get_block_state_id(&self.parent), "assembled") {
            swivel.assemble_next_tick = true;
        }
    }

    /// `copySequenceContextFrom`: the cogwheel takes the context on.
    fn copies_sequence(&self) -> bool {
        true
    }
}

impl BlockEntity for SwivelCog {
    /// The bearing ticks the cogwheel's countdown; the pass never finds it
    /// on its own.
    fn tick(&self, _world: &Arc<World>) {}

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self {
            position,
            kinetic: Mutex::new(kinetics::read_nbt(nbt)),
            parent: kinetics::plain_position(&position),
        }
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl SwivelCog {
    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Simulated's `SwivelBearingPlateBlockEntity`: the plate, kinetically one
/// with its bearing.
pub struct SwivelPlateBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    /// `parent` and `parentSubLevelId`: the bearing, and the sub-level it
    /// stands on if any.
    parent: Mutex<Option<(BlockPos, Option<Uuid>)>>,
    /// `assembling`: the plate goes on purpose, not broken.
    assembling: AtomicBool,
}

impl SwivelPlateBlockEntity {
    /// A fresh plate at `position`.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            parent: Mutex::new(None),
            assembling: AtomicBool::new(false),
        }
    }

    /// The plate behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn parent(&self) -> Option<(BlockPos, Option<Uuid>)> {
        *self
            .parent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `setParent`.
    pub fn set_parent(&self, parent: BlockPos, sub_level: Option<Uuid>) {
        *self
            .parent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((parent, sub_level));
    }

    /// `beforeAssembly`.
    pub fn set_assembling(&self) {
        self.assembling.store(true, Ordering::Relaxed);
    }

    /// `setParentAssembleNextTick`: an empty hand on the plate asks the
    /// bearing to assemble or let go.
    fn ask_parent(&self, world: &Arc<World>) {
        if let Some((parent, _)) = self.parent()
            && let Some(entity) = world.get_block_entity(&parent)
            && let Some(bearing) = SwivelBearingBlockEntity::of(&entity)
        {
            bearing.lock().assemble_next_tick = true;
        }
    }

    /// A plate broken in the world takes its bearing with it, without drops.
    fn destroy_bearing(&self, world: &Arc<World>) {
        if let Some((parent, _)) = self.parent()
            && Block::from_state_id(world.get_block_state_id(&parent)).name == BLOCK
        {
            world.break_block(
                &parent,
                None,
                BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
            );
        }
    }
}

impl Drop for SwivelPlateBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl KineticEntity for SwivelPlateBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `addPropagationLocations`: the bearing, wherever it is parked.
    fn linked_cells(&self) -> Vec<BlockPos> {
        self.parent()
            .map(|(parent, _)| parent)
            .into_iter()
            .collect()
    }

    /// `isCustomConnection` with the bearing: one to one.
    fn link_modifier(&self, to: &Arc<dyn BlockEntity>) -> Option<f32> {
        (self.parent().map(|(parent, _)| parent) == Some(to.get_position())).then_some(1.0)
    }
}

impl BlockEntity for SwivelPlateBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            false,
        ) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        if let Some((parent, sub_level)) = self.parent() {
            let mut tag = NbtCompound::new();
            write_block_pos(&mut tag, &parent);
            nbt.put_compound("ParentPos", tag);
            if let Some(sub_level) = sub_level {
                nbt.put_uuid("ParentSubLevelId", sub_level);
            }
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
        let plate = Self::new(position);
        let parent = nbt
            .get_compound("ParentPos")
            .or_else(|| nbt.get_compound("parent"))
            .and_then(read_block_pos);
        if let Some(parent) = parent {
            plate.set_parent(parent, nbt.get_uuid("ParentSubLevelId"));
        }
        *plate
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        plate
    }

    fn resource_location(&self) -> &'static str {
        PLATE_ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `remove`: a plate broken destroys its bearing, unless it goes on
    /// purpose.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        if !self.assembling.load(Ordering::Relaxed) {
            self.destroy_bearing(world);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `SwivelBearingBlock`.
pub struct SwivelBearingBlock;

impl BlockMetadata for SwivelBearingBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[BLOCK])
    }
}

impl BlockBehaviour for SwivelBearingBlock {
    /// `getStateForPlacement`: a `DirectionalKineticBlock`'s facing. The
    /// first tick says whether it locks.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        kinetics::blocks::directional_kinetic_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: an empty hand assembles the plate or lets it go; a
    /// cogwheel in hand places it through the item, anything else is the
    /// item's own business.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !args.item_stack.is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        toggle(
            args.world,
            *args.position,
            args.player.may_build(),
            args.player.get_entity().is_sneaking(),
        )
    }

    /// `ScrollOptionBehaviour.setValue`: when the bearing locks.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(bearing) = SwivelBearingBlockEntity::of(&entity) else {
            return;
        };
        let value = args.settings.value.clamp(0, 3);
        if bearing.lock().locking.value() != value {
            feedback_sound(args.world, args.position);
        }
        bearing.lock().locking = LockingSetting::of(value);
        args.world.sync_swivel(&entity);
    }
}

/// `useItemOn`'s empty hand: a player who may build and does not sneak asks
/// the bearing to assemble or let go next tick.
fn toggle(
    world: &Arc<World>,
    position: BlockPos,
    may_build: bool,
    sneaking: bool,
) -> BlockActionResult {
    if !may_build {
        return BlockActionResult::Fail;
    }
    if sneaking {
        return BlockActionResult::Fail;
    }
    if let Some(entity) = world.get_block_entity(&position)
        && let Some(bearing) = SwivelBearingBlockEntity::of(&entity)
    {
        bearing.lock().assemble_next_tick = true;
        return BlockActionResult::SuccessServer;
    }
    BlockActionResult::Pass
}

/// Simulated's `SwivelBearingPlateBlock`, the link block.
pub struct SwivelPlateBlock;

impl BlockMetadata for SwivelPlateBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[PLATE_BLOCK])
    }
}

impl BlockBehaviour for SwivelPlateBlock {
    /// `useItemOn` on the plate: an empty hand asks the bearing to assemble
    /// or let go; anything else in hand is the item's own business.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !args.player.may_build() || args.player.get_entity().is_sneaking() {
            return BlockActionResult::Fail;
        }
        if !args.item_stack.is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(plate) = SwivelPlateBlockEntity::of(&entity)
        {
            plate.ask_parent(args.world);
            return BlockActionResult::SuccessServer;
        }
        BlockActionResult::Pass
    }
}
