//! Create's rope pulley, rope and pulley magnet.
//!
//! Ported from `com.simibubi.create.content.contraptions.pulley`
//! (`PulleyBlock`, `PulleyBlockEntity`, `PulleyContraption`)
//! (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::MovementMode;
use super::entity::ControlledContraptionEntity;
use super::gather;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, OnStateReplacedArgs, PlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequencerInstructions,
};
use crate::mods::create::logistics::inventory;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;
use crate::world::sublevel::attachment;

/// `AllBlocks.ROPE_PULLEY` / `AllBlockEntityTypes.ROPE_PULLEY`.
pub const ROPE_PULLEY: &str = "create:rope_pulley";
/// `AllBlocks.ROPE`.
pub const ROPE: &str = "create:rope";
/// `AllBlocks.PULLEY_MAGNET`.
pub const PULLEY_MAGNET: &str = "create:pulley_magnet";

/// `CStress` impact for `create:rope_pulley`.
pub const STRESS_IMPACT: f32 = 4.0;
/// `CKinetics.maxRopeLength` default (Create 6.0.10: 384).
const MAX_ROPE_LENGTH: i32 = 384;
/// Lazy sync cadence while moving.
const SYNC_TICKS: u32 = 3;
/// Max linear speed in blocks/tick.
const MAX_LINEAR_SPEED: f32 = 0.49;

/// Create's `PulleyBlockEntity` (over `LinearActuatorBlockEntity`).
pub struct PulleyBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    offset: Mutex<f32>,
    initial_offset: AtomicI32,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    needs_contraption: AtomicBool,
    force_move: AtomicBool,
    waiting_for_speed_change: AtomicBool,
    mode: Mutex<MovementMode>,
    sequenced_offset_limit: Mutex<f64>,
    last_exception: Mutex<Option<String>>,
    contraption: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    mirror_parent: Mutex<Option<BlockPos>>,
    mirror_children: Mutex<Vec<BlockPos>>,
    sync_countdown: AtomicU32,
}

impl PulleyBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            offset: Mutex::new(0.0),
            initial_offset: AtomicI32::new(0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            needs_contraption: AtomicBool::new(true),
            force_move: AtomicBool::new(true),
            waiting_for_speed_change: AtomicBool::new(false),
            mode: Mutex::new(MovementMode::MovePlace),
            sequenced_offset_limit: Mutex::new(-1.0),
            last_exception: Mutex::new(None),
            contraption: Mutex::new(None),
            mirror_parent: Mutex::new(None),
            mirror_children: Mutex::new(Vec::new()),
            sync_countdown: AtomicU32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let pulley = Self::new(position);
        pulley
            .initial_offset
            .store(nbt.get_int("InitialOffset").unwrap_or(0), Ordering::Relaxed);
        pulley.needs_contraption.store(
            nbt.get_bool("NeedsContraption").unwrap_or(false),
            Ordering::Relaxed,
        );
        pulley
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        pulley
            .waiting_for_speed_change
            .store(nbt.get_bool("Waiting").unwrap_or(false), Ordering::Relaxed);
        *pulley
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("Offset").unwrap_or(0.0);
        *pulley
            .sequenced_offset_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_double("SequencedOffsetLimit").unwrap_or(-1.0);
        *pulley
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            MovementMode::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
        *pulley
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        *pulley
            .mirror_parent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            inventory::read_block_pos(nbt, "MirrorParent");
        if let Some(list) = nbt.get_list("MirrorChildren") {
            let children: Vec<BlockPos> = list
                .iter()
                .filter_map(|tag| {
                    tag.extract_compound()
                        .and_then(|c| inventory::read_block_pos(c, "Pos"))
                })
                .collect();
            *pulley
                .mirror_children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = children;
        }
        *pulley
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        pulley
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn effective_speed(&self) -> f32 {
        self.lock_kinetic().effective_speed()
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn is_passive(&self) -> bool {
        self.mirror_parent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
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

    /// `PulleyBlockEntity.getExtensionRange`.
    fn extension_range(&self, world: &Arc<World>) -> i32 {
        (self.position.0.y - 1 - world.get_bottom_y()).clamp(0, MAX_ROPE_LENGTH)
    }

    /// `LinearActuatorBlockEntity.getGridOffset`.
    fn grid_offset(&self, world: &Arc<World>, offset: f32) -> i32 {
        ((offset + 0.5) as i32).clamp(0, self.extension_range(world))
    }

    /// `PulleyBlockEntity.getMovementSpeed`: positive speed lowers rope (increases offset).
    fn movement_speed(&self, world: &Arc<World>) -> f32 {
        let mut movement = kinetics::convert_to_linear(self.effective_speed())
            .clamp(-MAX_LINEAR_SPEED, MAX_LINEAR_SPEED);
        let offset = self.offset();
        let ext = self.extension_range(world) as f32;
        movement = movement.clamp(0.0 - offset, ext - offset);
        let limit = self.sequenced_limit();
        if limit >= 0.0 {
            movement = movement.clamp(-(limit as f32), limit as f32);
        }
        movement
    }

    /// `PulleyBlockEntity.toPosition`.
    fn to_position(anchor: BlockPos, initial_offset: i32, offset: f32) -> Vector3<f64> {
        Vector3::new(
            f64::from(anchor.0.x),
            f64::from(anchor.0.y) + f64::from(initial_offset) - f64::from(offset),
            f64::from(anchor.0.z),
        )
    }

    fn reset_contraption_to_offset(&self) {
        if let Some(contraption) = self.contraption()
            && let Some((anchor, initial_offset)) = contraption.pulley_data()
        {
            contraption.set_position(Self::to_position(anchor, initial_offset, self.offset()));
        }
    }

    fn holds(&self, contraption: &ControlledContraptionEntity) -> bool {
        self.contraption()
            .is_some_and(|held| std::ptr::eq(Arc::as_ptr(&held), std::ptr::from_ref(contraption)))
    }

    fn attach(&self, world: &Arc<World>, contraption: &Arc<ControlledContraptionEntity>) {
        if contraption.pulley_data().is_none() {
            return;
        }
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(contraption));
        self.running.store(true, Ordering::Relaxed);
        self.reset_contraption_to_offset();
        self.tell(world);
    }

    pub(super) fn on_stall(&self, world: &Arc<World>) {
        self.tell(world);
    }

    pub(super) fn on_rope_broken(&self, world: &Arc<World>) {
        self.initial_offset.store(0, Ordering::Relaxed);
        self.set_offset(0.0);
        self.tell(world);
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// Removes placed `create:rope` and `create:pulley_magnet` blocks below
    /// this pulley down to `offset`, preserving waterlogged water.
    fn remove_ropes(&self, world: &Arc<World>) {
        let count = self.offset() as i32;
        let flags = BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_DROPS | BlockFlags::FORCE_STATE;
        for i in (1..=count).rev() {
            let pos = self.position.down_height(i);
            let (block, state) = world.get_block_and_state(&pos);
            if !matches!(block.name, ROPE | PULLEY_MAGNET) {
                continue;
            }
            let replacement =
                if pumpkin_data::mods::state_prop(state.id, "waterlogged") == Some("true") {
                    Block::WATER.default_state.id
                } else {
                    Block::AIR.default_state.id
                };
            world.set_block_state(&pos, replacement, flags);
        }
    }

    /// Places `create:pulley_magnet` at `offset` and `create:rope` for `1..offset`.
    fn create_ropes(&self, world: &Arc<World>) {
        let count = self.offset() as i32;
        if count <= 0 {
            return;
        }
        let flags = BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_DROPS | BlockFlags::FORCE_STATE;
        if let Some(magnet_block) = Block::from_registry_key(PULLEY_MAGNET) {
            let bottom = self.position.down_height(count);
            let (_, state) = world.get_block_and_state(&bottom);
            if state.hardness != -1.0 {
                let waterlogged = state.id == Block::WATER.default_state.id;
                if !state.is_air() && !waterlogged {
                    let drop = state.get_block_collision_shapes().next().is_none();
                    if drop {
                        world.break_block(&bottom, None, BlockFlags::NOTIFY_ALL);
                    }
                }
                let magnet = set_props(
                    magnet_block,
                    magnet_block.default_state.id,
                    &[("waterlogged", bool_str(waterlogged))],
                );
                world.set_block_state(&bottom, magnet, flags);
            }
        }
        if let Some(rope_block) = Block::from_registry_key(ROPE) {
            let mut water = Vec::with_capacity((count - 1).max(0) as usize);
            for i in 1..count {
                let pos = self.position.down_height(i);
                let (_, state) = world.get_block_and_state(&pos);
                let waterlogged = state.id == Block::WATER.default_state.id;
                water.push(waterlogged);
                if state.hardness != -1.0 && !state.is_air() && !waterlogged {
                    let drop = state.get_block_collision_shapes().next().is_none();
                    if drop {
                        world.break_block(&pos, None, BlockFlags::NOTIFY_ALL);
                    }
                }
            }
            for (idx, waterlogged) in water.into_iter().enumerate() {
                let pos = self.position.down_height((idx + 1) as i32);
                if world.get_block_state(&pos).hardness == -1.0 {
                    continue;
                }
                let rope = set_props(
                    rope_block,
                    rope_block.default_state.id,
                    &[("waterlogged", bool_str(waterlogged))],
                );
                world.set_block_state(&pos, rope, flags);
            }
        }
    }

    /// `PulleyBlockEntity.startMirroringOther`.
    fn start_mirroring(&self, world: &Arc<World>, parent: BlockPos, parent_offset: f32) {
        *self
            .mirror_parent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(parent);
        self.set_offset(parent_offset);
        self.running.store(true, Ordering::Relaxed);
        self.remove_ropes(world);
        self.tell(world);
    }

    /// `PulleyBlockEntity.assemble`.
    fn assemble(&self, world: &Arc<World>) -> Result<(), String> {
        if world.get_block(&self.position).name != ROPE_PULLEY {
            return Ok(());
        }
        let speed = self.effective_speed();
        if speed == 0.0 {
            return Ok(());
        }
        // Count existing rope / magnet blocks directly below the pulley.
        let mut count = 0i32;
        while count < MAX_ROPE_LENGTH {
            let next = self.position.down_height(count + 1);
            let name = world.get_block(&next).name;
            if !matches!(name, ROPE | PULLEY_MAGNET) {
                break;
            }
            count += 1;
        }
        self.set_offset(count as f32);
        let ext = self.extension_range(world);
        if (count >= ext && speed > 0.0) || (count <= 0 && speed < 0.0) {
            return Ok(());
        }

        self.needs_contraption.store(false, Ordering::Relaxed);
        self.initial_offset.store(count, Ordering::Relaxed);
        let move_dir = if speed > 0.0 {
            BlockDirection::Down
        } else {
            BlockDirection::Up
        };
        let gathered = gather::search_pulley(world, self.position, count)?;
        let contraption = gathered.as_ref().and_then(|g| {
            ControlledContraptionEntity::assemble_pulley(world, self.position, count, g, move_dir)
        });

        // If blocked while lowering into a solid unmovable structure, abort.
        if gathered.is_some() && contraption.is_none() && speed > 0.0 {
            return Ok(());
        }

        self.remove_ropes(world);
        self.running.store(true, Ordering::Relaxed);
        self.force_move.store(true, Ordering::Relaxed);

        if let Some(contraption) = contraption {
            // Find synchronized mirror pulleys above the assembled contraption.
            let anchor = self.position.down_height(count + 1);
            let mut mirrors = Vec::new();
            for local in contraption.top_collider_locals() {
                let candidate = BlockPos::new(
                    anchor.0.x + local.0.x,
                    self.position.0.y,
                    anchor.0.z + local.0.z,
                );
                if candidate == self.position {
                    continue;
                }
                if world.get_block(&candidate).name == ROPE_PULLEY
                    && with_pulley(world, &candidate, |child| !child.is_running()).unwrap_or(false)
                {
                    with_pulley(world, &candidate, |child| {
                        child.start_mirroring(world, self.position, count as f32);
                    });
                    mirrors.push(candidate);
                }
            }
            *self
                .mirror_children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = mirrors;
            self.needs_contraption.store(true, Ordering::Relaxed);
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(contraption);
            self.reset_contraption_to_offset();
        }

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
            && (self.offset() + 0.5) as i32 != self.initial_offset.load(Ordering::Relaxed)
        {
            self.waiting_for_speed_change.store(true, Ordering::Relaxed);
            return;
        }
        self.disassemble(world, false);
    }

    /// `PulleyBlockEntity.disassemble`.
    fn disassemble(&self, world: &Arc<World>, removing: bool) {
        let contraption = self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if !self.running.load(Ordering::Relaxed) && contraption.is_none() {
            return;
        }
        let snapped = self.grid_offset(world, self.offset()) as f32;
        self.set_offset(snapped);
        if !removing {
            self.create_ropes(world);
        }
        if !self.is_passive()
            && let Some(contraption) = contraption
        {
            if let Some((anchor, initial_offset)) = contraption.pulley_data() {
                contraption.set_position(Self::to_position(anchor, initial_offset, snapped));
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
        self.needs_contraption.store(false, Ordering::Relaxed);
        let children = std::mem::take(
            &mut *self
                .mirror_children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for child_pos in children {
            with_pulley(world, &child_pos, |child| {
                child.set_offset(snapped);
                *child
                    .mirror_parent
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                child.disassemble(world, false);
            });
        }
        self.tell(world);
    }

    fn move_and_collide(
        &self,
        world: &Arc<World>,
        contraption: &ControlledContraptionEntity,
    ) -> bool {
        if contraption.is_stalled() {
            contraption.set_contraption_motion(Vector3::new(0.0, 0.0, 0.0));
            return false;
        }
        let speed = self.movement_speed(world);
        let motion = Vector3::new(0.0, -f64::from(speed), 0.0);
        contraption.set_contraption_motion(motion);
        contraption.set_position(contraption.position() + motion);
        contraption.collide_blocks(world)
    }

    /// `PulleyBlockEntity.visitNewPosition`: empty rope lowering stops and
    /// attaches when it meets a solid block below.
    fn visit_new_position(&self, world: &Arc<World>, movement_speed: f32) {
        if self.contraption().is_some() || movement_speed <= 0.0 {
            return;
        }
        let pos_below = self
            .position
            .down_height((self.offset() + movement_speed) as i32 + 1);
        let (block, state) = world.get_block_and_state(&pos_below);
        if super::movement_necessary(block, state) && !attachment::brittle(block, state) {
            self.disassemble(world, false);
            self.assemble_next_tick.store(true, Ordering::Relaxed);
        }
    }

    fn handle_speed_changed(&self, world: &Arc<World>, prev_speed: f32) {
        self.set_sequenced_limit(-1.0);
        if self.is_passive() {
            return;
        }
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
                self.reset_contraption_to_offset();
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

    fn tick_actuator(&self, world: &Arc<World>) {
        if let Some(held) = self.contraption()
            && held.get_entity().is_removed()
        {
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        if self.is_passive() {
            return;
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
        let old_offset = self.offset();
        let new_offset = old_offset + movement_speed;
        if (new_offset as i32) != (old_offset as i32) {
            self.visit_new_position(world, movement_speed);
            if !self.running.load(Ordering::Relaxed) {
                return;
            }
        }
        if locked {
            self.force_move.store(true, Ordering::Relaxed);
            self.reset_contraption_to_offset();
            self.tell(world);
        }

        if let Some(ref c) = contraption
            && self.move_and_collide(world, c)
        {
            c.set_contraption_motion(Vector3::new(0.0, 0.0, 0.0));
            let snapped = self.grid_offset(world, self.offset()) as f32;
            self.set_offset(snapped);
            self.reset_contraption_to_offset();
            self.try_disassemble(world, false);
            return;
        }

        if contraption.as_ref().is_none_or(|c| !c.is_stalled()) {
            self.set_offset(new_offset);
        }

        let ext = self.extension_range(world) as f32;
        let cur = self.offset();
        if cur <= 0.0 || cur >= ext {
            let clamped = if cur <= 0.0 { 0.0 } else { ext };
            self.set_offset(clamped);
            if let Some(ref c) = contraption {
                let _ = self.move_and_collide(world, c);
                self.reset_contraption_to_offset();
            }
            self.try_disassemble(world, false);
            if self.waiting_for_speed_change.load(Ordering::Relaxed) {
                self.force_move.store(true, Ordering::Relaxed);
                self.tell(world);
            }
        }
    }

    fn write_common(&self, nbt: &mut NbtCompound, client: bool) {
        nbt.put_int("InitialOffset", self.initial_offset.load(Ordering::Relaxed));
        if let Some(parent) = *self
            .mirror_parent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            inventory::write_block_pos(nbt, "MirrorParent", parent);
        }
        let children = self
            .mirror_children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !children.is_empty() {
            let list: Vec<NbtTag> = children
                .iter()
                .map(|&pos| {
                    let mut c = NbtCompound::new();
                    inventory::write_block_pos(&mut c, "Pos", pos);
                    NbtTag::Compound(c)
                })
                .collect();
            nbt.put("MirrorChildren", NbtTag::List(list));
        }
        drop(children);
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

impl KineticEntity for PulleyBlockEntity {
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

impl BlockEntity for PulleyBlockEntity {
    fn resource_location(&self) -> &'static str {
        ROPE_PULLEY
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
    entity.as_any().is::<PulleyBlockEntity>()
}

pub(super) fn holds(entity: &dyn BlockEntity, contraption: &ControlledContraptionEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<PulleyBlockEntity>()
        .is_some_and(|pulley| pulley.holds(contraption))
}

pub(super) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<ControlledContraptionEntity>,
) {
    if let Some(pulley) = entity.as_any().downcast_ref::<PulleyBlockEntity>() {
        pulley.attach(world, contraption);
    }
}

fn with_pulley<R>(
    world: &Arc<World>,
    pos: &BlockPos,
    f: impl FnOnce(&PulleyBlockEntity) -> R,
) -> Option<R> {
    let be = world.get_block_entity(pos)?;
    be.as_any().downcast_ref::<PulleyBlockEntity>().map(f)
}

/// Clears a chain of rope/magnet blocks and resets the pulley above them.
fn clear_rope_column(world: &Arc<World>, start: BlockPos) {
    let flags = BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS;
    let mut up = start.up();
    for _ in 0..=MAX_ROPE_LENGTH {
        let name = world.get_block(&up).name;
        if name == ROPE_PULLEY {
            with_pulley(world, &up, |pulley| pulley.on_rope_broken(world));
            break;
        }
        if matches!(name, ROPE | PULLEY_MAGNET) {
            world.set_block_state(&up, Block::AIR.default_state.id, flags);
            up = up.up();
        } else {
            break;
        }
    }
    let mut down = start.down();
    for _ in 0..=MAX_ROPE_LENGTH {
        let name = world.get_block(&down).name;
        if matches!(name, ROPE | PULLEY_MAGNET) {
            world.set_block_state(&down, Block::AIR.default_state.id, flags);
            down = down.down();
        } else {
            break;
        }
    }
}

/// Create's `PulleyBlock` (`create:rope_pulley`).
pub struct RopePulleyBlock;

impl BlockMetadata for RopePulleyBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ROPE_PULLEY])
    }
}

impl BlockBehaviour for RopePulleyBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let preferred = kinetics::blocks::preferred_axis(args.world, args.position)
            .filter(|axis| *axis != pumpkin_data::block_properties::Axis::Y);
        let axis = preferred.unwrap_or_else(|| {
            args.player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction()
                .clockwise_around(pumpkin_data::block_properties::Axis::Y)
                .to_axis()
        });
        set_props(
            args.block,
            args.block.default_state.id,
            &[("axis", super::axis_name(axis))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PulleyBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            with_pulley(args.world, args.position, |pulley| {
                pulley.disassemble(args.world, true);
            });
            let below = args.position.down();
            if matches!(args.world.get_block(&below).name, ROPE | PULLEY_MAGNET) {
                args.world.set_block_state(
                    &below,
                    Block::AIR.default_state.id,
                    BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
                );
                clear_rope_column(args.world, below);
            }
            if let Some(be) = args.world.get_block_entity(args.position) {
                kinetics::removed(args.world, &be);
            }
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.item_stack.is_empty() && !args.player.get_entity().is_sneaking() {
            with_pulley(args.world, args.position, |pulley| {
                pulley.assemble_next_tick.store(true, Ordering::Relaxed);
            });
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        with_pulley(args.world, args.position, |pulley| {
            *pulley
                .mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                MovementMode::from_index(args.settings.value);
            pulley
                .waiting_for_speed_change
                .store(false, Ordering::Relaxed);
            pulley.tell(args.world);
        });
        feedback_sound(args.world, args.position);
    }
}

/// Create's `PulleyBlock.RopeBlock` & `MagnetBlock` (`create:rope` & `create:pulley_magnet`).
pub struct RopeSegmentBlock;

impl BlockMetadata for RopeSegmentBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ROPE, PULLEY_MAGNET])
    }
}

impl BlockBehaviour for RopeSegmentBlock {
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if args.moved {
            return;
        }
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            clear_rope_column(args.world, *args.position);
        }
    }
}
