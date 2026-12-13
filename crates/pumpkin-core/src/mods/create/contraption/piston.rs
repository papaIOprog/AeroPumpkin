//! Create's mechanical piston, sticky mechanical piston, extension pole and
//! piston head.
//!
//! Ported from `com.simibubi.create.content.contraptions.piston`
//! (`LinearActuatorBlockEntity`, `MechanicalPistonBlock`,
//! `MechanicalPistonBlockEntity`, `PistonExtensionPoleBlock`,
//! `MechanicalPistonHeadBlock`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, FacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::MovementMode;
use super::entity::ControlledContraptionEntity;
use super::gather;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, BrokenArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, set_props};
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequencerInstructions,
};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

/// `AllBlocks.MECHANICAL_PISTON`.
pub const PISTON: &str = "create:mechanical_piston";
/// `AllBlocks.STICKY_MECHANICAL_PISTON`.
pub const STICKY_PISTON: &str = "create:sticky_mechanical_piston";
/// `AllBlockEntityTypes.MECHANICAL_PISTON`.
pub const PISTON_BE: &str = "create:mechanical_piston";
/// `AllBlocks.PISTON_EXTENSION_POLE`.
pub const EXTENSION_POLE: &str = "create:piston_extension_pole";
/// `AllBlocks.MECHANICAL_PISTON_HEAD`.
pub const PISTON_HEAD: &str = "create:mechanical_piston_head";

/// `CStress` impact for mechanical and sticky mechanical pistons.
pub const STRESS_IMPACT: f32 = 4.0;
/// `LinearActuatorBlockEntity` lazy sync cadence.
const SYNC_TICKS: u32 = 3;
/// `LinearActuatorBlockEntity` max linear speed (blocks/tick).
const MAX_LINEAR_SPEED: f32 = 0.49;

/// Create's `MechanicalPistonBlockEntity` (over `LinearActuatorBlockEntity`).
pub struct MechanicalPistonBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    offset: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    needs_contraption: AtomicBool,
    force_move: AtomicBool,
    waiting_for_speed_change: AtomicBool,
    mode: Mutex<MovementMode>,
    extension_length: AtomicI32,
    sequenced_offset_limit: Mutex<f64>,
    last_exception: Mutex<Option<String>>,
    contraption: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    sync_countdown: AtomicU32,
}

impl MechanicalPistonBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            offset: Mutex::new(0.0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            needs_contraption: AtomicBool::new(true),
            force_move: AtomicBool::new(true),
            waiting_for_speed_change: AtomicBool::new(false),
            mode: Mutex::new(MovementMode::MovePlace),
            extension_length: AtomicI32::new(0),
            sequenced_offset_limit: Mutex::new(-1.0),
            last_exception: Mutex::new(None),
            contraption: Mutex::new(None),
            sync_countdown: AtomicU32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let piston = Self::new(position);
        piston.extension_length.store(
            nbt.get_int("ExtensionLength").unwrap_or(0),
            Ordering::Relaxed,
        );
        piston
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        piston
            .waiting_for_speed_change
            .store(nbt.get_bool("Waiting").unwrap_or(false), Ordering::Relaxed);
        *piston
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("Offset").unwrap_or(0.0);
        *piston
            .sequenced_offset_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_double("SequencedOffsetLimit").unwrap_or(-1.0);
        *piston
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            MovementMode::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
        *piston
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        *piston
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        piston
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn effective_speed(&self) -> f32 {
        self.lock_kinetic().effective_speed()
    }

    fn offset(&self) -> f32 {
        *self
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_offset(&self, offset: f32) {
        *self
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = offset;
    }

    fn sequenced_limit(&self) -> f64 {
        *self
            .sequenced_offset_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_sequenced_limit(&self, limit: f64) {
        *self
            .sequenced_offset_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = limit;
    }

    fn mode(&self) -> MovementMode {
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

    fn facing(&self, world: &Arc<World>) -> Option<BlockDirection> {
        super::facing_of(world.get_block_state_id(&self.position))
    }

    /// `MechanicalPistonBlockEntity.getMovementSpeed` sign factor.
    fn movement_modifier(facing: BlockDirection) -> f32 {
        let step = if matches!(
            facing,
            BlockDirection::East | BlockDirection::Up | BlockDirection::South
        ) {
            1.0
        } else {
            -1.0
        };
        if facing.to_axis() == Axis::Z {
            -step
        } else {
            step
        }
    }

    /// Unclamped linear movement speed in blocks/tick (positive = extend, negative = retract).
    fn raw_movement_speed(&self, facing: BlockDirection) -> f32 {
        let speed = self.effective_speed();
        kinetics::convert_to_linear(speed).clamp(-MAX_LINEAR_SPEED, MAX_LINEAR_SPEED)
            * -Self::movement_modifier(facing)
    }

    /// `MechanicalPistonBlockEntity.getMovementSpeed`.
    fn movement_speed(&self, world: &Arc<World>) -> f32 {
        let Some(facing) = self.facing(world) else {
            return 0.0;
        };
        let mut movement = self.raw_movement_speed(facing);
        let offset = self.offset();
        let ext = self.extension_length.load(Ordering::Relaxed) as f32;
        movement = movement.clamp(0.0 - offset, ext - offset);
        let limit = self.sequenced_limit();
        if limit >= 0.0 {
            movement = movement.clamp(-(limit as f32), limit as f32);
        }
        movement
    }

    /// `LinearActuatorBlockEntity.getGridOffset`.
    fn grid_offset(&self, offset: f32) -> i32 {
        let ext = self.extension_length.load(Ordering::Relaxed);
        ((offset + 0.5) as i32).clamp(0, ext)
    }

    /// `MechanicalPistonBlockEntity.toPosition`.
    fn to_position(facing: BlockDirection, anchor: BlockPos, offset: f32) -> Vector3<f64> {
        let dir = facing.to_offset().to_f64();
        anchor.0.to_f64() + dir * f64::from(offset)
    }

    /// `LinearActuatorBlockEntity.resetContraptionToOffset`.
    fn reset_contraption_to_offset(&self, world: &Arc<World>) {
        let Some(contraption) = self.contraption() else {
            return;
        };
        let Some((anchor, _, _, _)) = contraption.piston_data() else {
            return;
        };
        let Some(facing) = self.facing(world) else {
            return;
        };
        contraption.set_position(Self::to_position(facing, anchor, self.offset()));
    }

    fn holds(&self, contraption: &ControlledContraptionEntity) -> bool {
        self.contraption()
            .is_some_and(|held| std::ptr::eq(Arc::as_ptr(&held), std::ptr::from_ref(contraption)))
    }

    /// `LinearActuatorBlockEntity.attach`.
    fn attach(&self, world: &Arc<World>, contraption: &Arc<ControlledContraptionEntity>) {
        if contraption.piston_data().is_none() {
            return;
        }
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(contraption));
        self.running.store(true, Ordering::Relaxed);
        self.reset_contraption_to_offset(world);
        self.tell(world);
    }

    pub(super) fn on_stall(&self, world: &Arc<World>) {
        self.tell(world);
    }

    pub(super) fn on_length_broken(&self, world: &Arc<World>) {
        self.set_offset(0.0);
        self.tell(world);
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `MechanicalPistonBlockEntity.assemble`.
    fn assemble(&self, world: &Arc<World>) -> Result<(), String> {
        let block = world.get_block(&self.position);
        if !matches!(block.name, PISTON | STICKY_PISTON) {
            return Ok(());
        }
        let Some(facing) = self.facing(world) else {
            return Ok(());
        };
        let speed = self.effective_speed();
        if speed == 0.0 {
            return Ok(());
        }
        let raw_speed = self.raw_movement_speed(facing);
        let retract = raw_speed < 0.0;
        let Some(gathered) = gather::search_piston(world, self.position, facing, retract)? else {
            return Ok(());
        };
        let ext = gathered.extension_length;
        self.extension_length.store(ext, Ordering::Relaxed);
        let resulting_offset = gathered.initial_length as f32 + raw_speed.signum() * 0.5;
        if resulting_offset <= 0.0 || resulting_offset >= ext as f32 {
            return Ok(());
        }
        let move_dir = if retract { facing.opposite() } else { facing };
        let Some(contraption) = ControlledContraptionEntity::assemble_piston(
            world,
            self.position,
            facing,
            &gathered,
            move_dir,
        ) else {
            return Ok(());
        };
        self.running.store(true, Ordering::Relaxed);
        self.set_offset(gathered.initial_length as f32);
        self.force_move.store(true, Ordering::Relaxed);
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(contraption);
        self.reset_contraption_to_offset(world);
        self.tell(world);
        play_named_sound(
            world,
            "create:contraption_assemble",
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            0.35,
            1.0,
            None,
        );
        Ok(())
    }

    /// `LinearActuatorBlockEntity.tryDisassemble`.
    fn try_disassemble(&self, world: &Arc<World>, removing: bool) {
        if removing {
            self.disassemble(world, true);
            return;
        }
        let mode = self.mode();
        if mode == MovementMode::MoveNeverPlace {
            self.waiting_for_speed_change.store(true, Ordering::Relaxed);
            return;
        }
        if mode == MovementMode::MovePlaceReturned
            && let Some(contraption) = self.contraption()
            && let Some((_, initial_length, _, _)) = contraption.piston_data()
            && (self.offset() + 0.5) as i32 != initial_length
        {
            self.waiting_for_speed_change.store(true, Ordering::Relaxed);
            return;
        }
        self.disassemble(world, false);
    }

    /// `MechanicalPistonBlockEntity.disassemble`.
    fn disassemble(&self, world: &Arc<World>, removing: bool) {
        let contraption = self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if !self.running.load(Ordering::Relaxed) && contraption.is_none() {
            return;
        }
        if !removing {
            let (block, state) = world.get_block_and_state(&self.position);
            if matches!(block.name, PISTON | STICKY_PISTON) {
                let extended = set_props(block, state.id, &[("state", "extended")]);
                world.set_block_state(
                    &self.position,
                    extended,
                    BlockFlags::NOTIFY_ALL | BlockFlags::FORCE_STATE,
                );
            }
        }
        if let Some(contraption) = contraption {
            if let Some((anchor, _, _, orientation)) = contraption.piston_data() {
                contraption.set_position(Self::to_position(orientation, anchor, self.offset()));
            }
            contraption.disassemble(world);
            play_named_sound(
                world,
                "create:contraption_disassemble",
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.35,
                1.0,
                None,
            );
        }
        self.running.store(false, Ordering::Relaxed);
        self.tell(world);
    }

    /// `LinearActuatorBlockEntity.moveAndCollideContraption`.
    fn move_and_collide(
        &self,
        world: &Arc<World>,
        contraption: &ControlledContraptionEntity,
    ) -> bool {
        if contraption.is_stalled() {
            contraption.set_contraption_motion(Vector3::new(0.0, 0.0, 0.0));
            return false;
        }
        let Some(facing) = self.facing(world) else {
            return false;
        };
        let speed = self.movement_speed(world);
        let motion = facing.to_offset().to_f64() * f64::from(speed);
        contraption.set_contraption_motion(motion);
        contraption.set_position(contraption.position() + motion);
        contraption.collide_blocks(world)
    }

    /// `LinearActuatorBlockEntity.onSpeedChanged`.
    fn handle_speed_changed(&self, world: &Arc<World>, prev_speed: f32) {
        self.set_sequenced_limit(-1.0);
        self.assemble_next_tick.store(true, Ordering::Relaxed);
        self.waiting_for_speed_change
            .store(false, Ordering::Relaxed);
        let speed = self.effective_speed();
        if let Some(contraption) = self.contraption()
            && prev_speed != 0.0
            && prev_speed.signum() != speed.signum()
        {
            if !contraption.is_stalled() {
                let snapped = (self.offset() * 16.0).round() as i32 / 16;
                self.set_offset(snapped as f32);
                self.reset_contraption_to_offset(world);
            }
            contraption.stop(world);
        }
        let data = *self.lock_kinetic();
        if let Some(seq) = data.sequence
            && seq.instruction == SequencerInstructions::TurnDistance
        {
            self.set_sequenced_limit(seq.effective_value(data.speed));
        }
    }

    /// `LinearActuatorBlockEntity.tick`.
    fn tick_actuator(&self, world: &Arc<World>) {
        // Clear discarded contraption reference.
        if let Some(held) = self.contraption()
            && held.get_entity().is_removed()
        {
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }

        if self.waiting_for_speed_change.load(Ordering::Relaxed) {
            if let Some(contraption) = self.contraption() {
                contraption.set_contraption_motion(Vector3::new(0.0, 0.0, 0.0));
            }
            return;
        }

        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            if self.running.load(Ordering::Relaxed) {
                if self.effective_speed() == 0.0 {
                    self.try_disassemble(world, false);
                } else {
                    self.tell(world);
                }
            } else {
                if self.effective_speed() != 0.0 {
                    let result = self.assemble(world);
                    *self
                        .last_exception
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = result.err();
                }
                self.tell(world);
            }
            return;
        }

        if !self.running.load(Ordering::Relaxed) {
            return;
        }
        let contraption = self.contraption();
        if self.needs_contraption.load(Ordering::Relaxed) && contraption.is_none() {
            return;
        }

        let movement_speed = self.movement_speed(world);
        let mut locked = false;
        let limit = self.sequenced_limit();
        if limit > 0.0 {
            let next_limit = (limit - f64::from(movement_speed.abs())).max(0.0);
            self.set_sequenced_limit(next_limit);
            locked = next_limit == 0.0;
        }
        let new_offset = self.offset() + movement_speed;
        if locked {
            self.force_move.store(true, Ordering::Relaxed);
            self.reset_contraption_to_offset(world);
            self.tell(world);
        }

        if let Some(ref c) = contraption
            && self.move_and_collide(world, c)
        {
            c.set_contraption_motion(Vector3::new(0.0, 0.0, 0.0));
            let snapped = self.grid_offset(self.offset()) as f32;
            self.set_offset(snapped);
            self.reset_contraption_to_offset(world);
            self.try_disassemble(world, false);
            if !self.running.load(Ordering::Relaxed) && self.movement_speed(world) > 0.0 {
                self.assemble_next_tick.store(true, Ordering::Relaxed);
            }
            return;
        }

        if contraption.as_ref().is_none_or(|c| !c.is_stalled()) {
            self.set_offset(new_offset);
        }

        let ext = self.extension_length.load(Ordering::Relaxed) as f32;
        let cur = self.offset();
        if cur <= 0.0 || cur >= ext {
            let clamped = if cur <= 0.0 { 0.0 } else { ext };
            self.set_offset(clamped);
            if let Some(ref c) = contraption {
                let _ = self.move_and_collide(world, c);
                self.reset_contraption_to_offset(world);
            }
            self.try_disassemble(world, false);
            if self.waiting_for_speed_change.load(Ordering::Relaxed) {
                self.force_move.store(true, Ordering::Relaxed);
                self.tell(world);
            }
        }
    }

    fn write_common(&self, nbt: &mut NbtCompound, client: bool) {
        nbt.put_int(
            "ExtensionLength",
            self.extension_length.load(Ordering::Relaxed),
        );
        nbt.put_bool("Running", self.running.load(Ordering::Relaxed));
        nbt.put_bool(
            "Waiting",
            self.waiting_for_speed_change.load(Ordering::Relaxed),
        );
        nbt.put_float("Offset", self.offset());
        let limit = self.sequenced_limit();
        if limit >= 0.0 {
            nbt.put_double("SequencedOffsetLimit", limit);
        }
        nbt.put_int("ScrollValue", self.mode().index());
        super::write_assembly_exception(
            nbt,
            self.last_exception
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_deref(),
        );
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
        if client && self.force_move.swap(false, Ordering::Relaxed) {
            nbt.put_bool("ForceMovement", true);
        }
    }
}

impl KineticEntity for MechanicalPistonBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }

    fn speed_changed(&self, world: &Arc<World>, prev_speed: f32) {
        self.handle_speed_changed(world, prev_speed);
    }
}

impl BlockEntity for MechanicalPistonBlockEntity {
    fn resource_location(&self) -> &'static str {
        PISTON_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        self.tick_actuator(world);
        if self.contraption().is_some() {
            let count = self.sync_countdown.fetch_add(1, Ordering::Relaxed) + 1;
            if count >= SYNC_TICKS {
                self.sync_countdown.store(0, Ordering::Relaxed);
                self.tell(world);
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_common(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_common(&mut nbt, true);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    entity.as_any().is::<MechanicalPistonBlockEntity>()
}

pub(super) fn holds(entity: &dyn BlockEntity, contraption: &ControlledContraptionEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<MechanicalPistonBlockEntity>()
        .is_some_and(|piston| piston.holds(contraption))
}

pub(super) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<ControlledContraptionEntity>,
) {
    if let Some(piston) = entity
        .as_any()
        .downcast_ref::<MechanicalPistonBlockEntity>()
    {
        piston.attach(world, contraption);
    }
}

fn with_piston<R>(
    world: &Arc<World>,
    pos: &BlockPos,
    f: impl FnOnce(&MechanicalPistonBlockEntity) -> R,
) -> Option<R> {
    let be = world.get_block_entity(pos)?;
    be.as_any()
        .downcast_ref::<MechanicalPistonBlockEntity>()
        .map(f)
}

/// Cascades destruction of attached front poles/head when a piston or one of
/// its poles/head is broken by a player (`MechanicalPistonBlock.playerWillDestroy`).
fn destroy_extension_chain(
    world: &Arc<World>,
    origin: BlockPos,
    direction: BlockDirection,
    drop: bool,
) {
    let flags = if drop {
        BlockFlags::NOTIFY_ALL
    } else {
        BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS
    };
    // Walk forward toward the head.
    let mut cursor = origin;
    for _ in 0..=gather::MAX_PISTON_POLES {
        cursor = cursor.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&cursor);
        let aligned =
            super::facing_of(state.id).is_some_and(|f| f.to_axis() == direction.to_axis());
        if block.name == EXTENSION_POLE && aligned {
            world.break_block(&cursor, None, flags);
        } else if block.name == PISTON_HEAD && super::facing_of(state.id) == Some(direction) {
            world.break_block(&cursor, None, flags);
            break;
        } else {
            break;
        }
    }
    // Walk backward toward the piston base.
    let mut back = origin;
    for _ in 0..=gather::MAX_PISTON_POLES {
        back = back.offset(direction.opposite().to_offset());
        let (block, state) = world.get_block_and_state(&back);
        if matches!(block.name, PISTON | STICKY_PISTON)
            && super::facing_of(state.id) == Some(direction)
        {
            if mods::state_prop(state.id, "state") == Some("extended") {
                let retracted = set_props(block, state.id, &[("state", "retracted")]);
                world.set_block_state(&back, retracted, BlockFlags::NOTIFY_ALL);
                with_piston(world, &back, |piston| piston.on_length_broken(world));
            }
            break;
        }
        let aligned =
            super::facing_of(state.id).is_some_and(|f| f.to_axis() == direction.to_axis());
        if block.name == EXTENSION_POLE && aligned {
            world.break_block(&back, None, flags);
        } else {
            break;
        }
    }
}

/// Create's `MechanicalPistonBlock` (`create:mechanical_piston` & `create:sticky_mechanical_piston`).
pub struct MechanicalPistonBlock;

impl BlockMetadata for MechanicalPistonBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PISTON, STICKY_PISTON])
    }
}

impl BlockBehaviour for MechanicalPistonBlock {
    /// `DirectionalAxisKineticBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let looking = args.player.get_entity().get_facing().to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            looking.opposite()
        };
        let preferred = kinetics::blocks::preferred_axis(args.world, args.position)
            .filter(|axis| *axis != facing.to_axis());
        let axis_along_first = preferred.map_or_else(
            || facing.to_axis() != Axis::X,
            |axis| kinetics::rotation::axis_across(facing, true) == axis,
        );
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("axis_along_first", bool_str(axis_along_first)),
                ("state", "retracted"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(MechanicalPistonBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            with_piston(args.world, args.position, |piston| {
                piston.disassemble(args.world, true);
            });
            if let Some(be) = args.world.get_block_entity(args.position) {
                kinetics::removed(args.world, &be);
            }
        }
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        if mods::state_prop(args.state.id, "state") == Some("extended")
            && let Some(facing) = super::facing_of(args.state.id)
        {
            let drop = args.player.gamemode.load() != GameMode::Creative;
            destroy_extension_chain(args.world, *args.position, facing, drop);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let Some(facing) = super::facing_of(state) else {
            return;
        };
        let back = args.position.offset(facing.opposite().to_offset());
        let (back_block, back_state) = args.world.get_block_and_state(&back);
        if back_block.name == EXTENSION_POLE
            && super::facing_of(back_state.id).is_some_and(|f| f.to_axis() == facing.to_axis())
        {
            with_piston(args.world, args.position, |piston| {
                let mut exc = piston
                    .last_exception
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if exc.is_some() {
                    *exc = None;
                    drop(exc);
                    piston.tell(args.world);
                }
            });
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        let piston_state = mods::state_prop(state, "state");
        if wrench::is_wrench(args.item_stack) {
            if piston_state != Some("retracted") {
                return BlockActionResult::Pass;
            }
            return wrench::use_on(&args);
        }
        // Slimeball on retracted non-sticky piston's front face makes it sticky.
        if args.block.name == PISTON
            && piston_state == Some("retracted")
            && super::facing_of(state) == Some(*args.hit.face)
            && (args.item_stack.item.id == pumpkin_data::item::Item::SLIME_BALL.id
                || args.item_stack.item.has_tag(&tag::Item::C_SLIME_BALLS))
            && let Some(sticky_block) = Block::from_registry_key(STICKY_PISTON)
        {
            let facing_str = mods::state_prop(state, "facing").unwrap_or("north");
            let along_str = mods::state_prop(state, "axis_along_first").unwrap_or("false");
            let next = set_props(
                sticky_block,
                sticky_block.default_state.id,
                &[
                    ("facing", facing_str),
                    ("axis_along_first", along_str),
                    ("state", "retracted"),
                ],
            );
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            if args.player.gamemode.load() != GameMode::Creative {
                args.item_stack.decrement(1);
            }
            args.world.play_sound_fine(
                Sound::BlockSlimeBlockPlace,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            return BlockActionResult::Success;
        }
        if args.item_stack.is_empty() && !args.player.get_entity().is_sneaking() {
            with_piston(args.world, args.position, |piston| {
                piston.assemble_next_tick.store(true, Ordering::Relaxed);
            });
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        with_piston(args.world, args.position, |piston| {
            *piston
                .mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                MovementMode::from_index(args.settings.value);
            piston
                .waiting_for_speed_change
                .store(false, Ordering::Relaxed);
            piston.tell(args.world);
        });
        feedback_sound(args.world, args.position);
    }
}

/// Create's `PistonExtensionPoleBlock` (`create:piston_extension_pole`).
pub struct PistonExtensionPoleBlock;

impl BlockMetadata for PistonExtensionPoleBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[EXTENSION_POLE])
    }
}

impl BlockBehaviour for PistonExtensionPoleBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked_face = args.direction.opposite();
        let against = args.position.offset(args.direction.to_offset());
        let (against_block, against_state) = args.world.get_block_and_state(&against);
        let facing = if against_block.name == EXTENSION_POLE
            || matches!(against_block.name, PISTON | STICKY_PISTON | PISTON_HEAD)
        {
            super::facing_of(against_state.id).unwrap_or(clicked_face)
        } else {
            clicked_face
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        let Some(facing) = super::facing_of(args.state.id) else {
            return;
        };
        let drop = args.player.gamemode.load() != GameMode::Creative;
        // Only cascade if this pole belongs to an extended piston along either way.
        for dir in [facing, facing.opposite()] {
            let mut probe = *args.position;
            for _ in 0..=gather::MAX_PISTON_POLES {
                probe = probe.offset(dir.opposite().to_offset());
                let (b, s) = args.world.get_block_and_state(&probe);
                if matches!(b.name, PISTON | STICKY_PISTON)
                    && super::facing_of(s.id) == Some(dir)
                    && mods::state_prop(s.id, "state") == Some("extended")
                {
                    destroy_extension_chain(args.world, *args.position, dir, drop);
                    return;
                }
                if b.name != EXTENSION_POLE
                    || !super::facing_of(s.id).is_some_and(|f| f.to_axis() == dir.to_axis())
                {
                    break;
                }
            }
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `MechanicalPistonHeadBlock` (`create:mechanical_piston_head`).
pub struct MechanicalPistonHeadBlock;

impl BlockMetadata for MechanicalPistonHeadBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PISTON_HEAD])
    }
}

impl BlockBehaviour for MechanicalPistonHeadBlock {
    fn broken(&self, args: BrokenArgs<'_>) {
        if let Some(facing) = super::facing_of(args.state.id) {
            let drop = args.player.gamemode.load() != GameMode::Creative;
            destroy_extension_chain(args.world, *args.position, facing, drop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piston_movement_modifier_flips_on_z_axis_like_create() {
        assert_eq!(
            MechanicalPistonBlockEntity::movement_modifier(BlockDirection::Up),
            1.0
        );
        assert_eq!(
            MechanicalPistonBlockEntity::movement_modifier(BlockDirection::Down),
            -1.0
        );
        assert_eq!(
            MechanicalPistonBlockEntity::movement_modifier(BlockDirection::East),
            1.0
        );
        assert_eq!(
            MechanicalPistonBlockEntity::movement_modifier(BlockDirection::West),
            -1.0
        );
        assert_eq!(
            MechanicalPistonBlockEntity::movement_modifier(BlockDirection::South),
            -1.0
        );
        assert_eq!(
            MechanicalPistonBlockEntity::movement_modifier(BlockDirection::North),
            1.0
        );
    }
}
