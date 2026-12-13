//! Create's gantry shaft and gantry carriage (pinion).
//!
//! Ported from `com.simibubi.create.content.kinetics.gantry` and
//! `com.simibubi.create.content.contraptions.gantry` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, FacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::entity::ControlledContraptionEntity;
use super::gather;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, flag, set_props};
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequencerInstructions,
};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

/// `AllBlocks.GANTRY_SHAFT` / `AllBlockEntityTypes.GANTRY_SHAFT`.
pub const GANTRY_SHAFT: &str = "create:gantry_shaft";
/// `AllBlocks.GANTRY_CARRIAGE`.
pub const GANTRY_CARRIAGE: &str = "create:gantry_carriage";
/// `AllBlockEntityTypes.GANTRY_PINION` (block entity of `create:gantry_carriage`).
pub const GANTRY_PINION_BE: &str = "create:gantry_pinion";

const MAX_LINEAR_SPEED: f32 = 0.49;

/// What a moving `GantryContraptionEntity` reads from the shaft behind its
/// carriage each tick (`GantryContraptionEntity.checkPinionShaft`).
pub(super) struct ShaftStatus {
    pub facing: BlockDirection,
    pub powered: bool,
    pub pinion_speed: f32,
    pub can_assemble: bool,
}

/// `GantryCarriageBlockEntity.getGantryPinionModifier`: speed sign between a
/// powered gantry shaft and its attached carriage.
#[must_use]
pub(in crate::mods::create) const fn gantry_pinion_modifier(
    shaft_facing: BlockDirection,
    pinion_dir: BlockDirection,
) -> f32 {
    let dir_mod = if matches!(
        shaft_facing,
        BlockDirection::East | BlockDirection::Up | BlockDirection::South
    ) {
        1.0
    } else {
        -1.0
    };
    let flip = match shaft_facing.to_axis() {
        Axis::Y => matches!(pinion_dir, BlockDirection::North | BlockDirection::East),
        Axis::X => matches!(pinion_dir, BlockDirection::Down | BlockDirection::South),
        Axis::Z => matches!(pinion_dir, BlockDirection::Up | BlockDirection::West),
    };
    if flip { -dir_mod } else { dir_mod }
}

/// Reads the live status of a gantry shaft at `pos` for a moving gantry contraption.
pub(super) fn shaft_status(world: &Arc<World>, pos: &BlockPos) -> Option<ShaftStatus> {
    let (block, state) = world.get_block_and_state(pos);
    if block.name != GANTRY_SHAFT {
        return None;
    }
    let facing = super::facing_of(state.id)?;
    let powered = flag(state.id, "powered");
    let be = world.get_block_entity(pos)?;
    let shaft = be.as_any().downcast_ref::<GantryShaftBlockEntity>()?;
    let pinion_speed = shaft.pinion_movement_speed();
    let can_assemble = !powered && can_assemble_part(state.id, pinion_speed);
    Some(ShaftStatus {
        facing,
        powered,
        pinion_speed,
        can_assemble,
    })
}

fn can_assemble_part(state: BlockStateId, pinion_speed: f32) -> bool {
    match mods::state_prop(state, "part") {
        Some("start") => pinion_speed > 0.0,
        Some("end") => pinion_speed < 0.0,
        Some("middle") => pinion_speed != 0.0,
        _ => false,
    }
}

/// Computes `GantryShaftBlock.PART` from neighbours along `facing`.
fn compute_part(world: &World, pos: &BlockPos, facing: BlockDirection) -> &'static str {
    let matches_same = |at: BlockPos| {
        let (b, s) = world.get_block_and_state(&at);
        b.name == GANTRY_SHAFT && super::facing_of(s.id) == Some(facing)
    };
    let ahead = matches_same(pos.offset(facing.to_offset()));
    let behind = matches_same(pos.offset(facing.opposite().to_offset()));
    match (ahead, behind) {
        (true, true) => "middle",
        (true, false) => "start",
        (false, true) => "end",
        (false, false) => "single",
    }
}

/// Collects every contiguous `create:gantry_shaft` sharing `facing` along its line.
fn shaft_chain(world: &World, start: BlockPos, facing: BlockDirection) -> Vec<BlockPos> {
    let mut chain = vec![start];
    for step in [facing.to_offset(), facing.opposite().to_offset()] {
        let mut cursor = start;
        for _ in 0..256 {
            cursor = cursor.offset(step);
            let (b, s) = world.get_block_and_state(&cursor);
            if b.name != GANTRY_SHAFT || super::facing_of(s.id) != Some(facing) {
                break;
            }
            chain.push(cursor);
        }
    }
    chain
}

/// Propagates redstone power across a contiguous same-facing gantry shaft line.
fn sync_shaft_chain_power(world: &Arc<World>, start: BlockPos, facing: BlockDirection) {
    let chain = shaft_chain(world, start, facing);
    let should_power = chain
        .iter()
        .any(|pos| block_receives_redstone_power(world, pos));
    for pos in chain {
        let (block, state) = world.get_block_and_state(&pos);
        if block.name != GANTRY_SHAFT {
            continue;
        }
        if flag(state.id, "powered") == should_power {
            continue;
        }
        let next = set_props(block, state.id, &[("powered", bool_str(should_power))]);
        if let Some(be) = world.get_block_entity(&pos) {
            kinetics::removed(world, &be);
        }
        world.set_block_state(&pos, next, BlockFlags::NOTIFY_LISTENERS);
        kinetics::reset(world, &pos);
        if !should_power {
            check_attached_carriages(world, &pos, facing);
        }
    }
}

fn check_attached_carriages(
    world: &Arc<World>,
    shaft_pos: &BlockPos,
    shaft_facing: BlockDirection,
) {
    for dir in BlockDirection::all() {
        if dir.to_axis() == shaft_facing.to_axis() {
            continue;
        }
        let pos = shaft_pos.offset(dir.to_offset());
        let (block, state) = world.get_block_and_state(&pos);
        if block.name == GANTRY_CARRIAGE
            && super::facing_of(state.id) == Some(dir)
            && let Some(be) = world.get_block_entity(&pos)
            && let Some(carriage) = be.as_any().downcast_ref::<GantryCarriageBlockEntity>()
        {
            carriage.queue_assembly();
        }
    }
}

// ---------------------------------------------------------------------------
// GantryShaftBlockEntity & GantryShaftBlock
// ---------------------------------------------------------------------------

/// Create's `GantryShaftBlockEntity`.
pub struct GantryShaftBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
}

impl GantryShaftBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let shaft = Self::new(position);
        *shaft
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        shaft
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `GantryShaftBlockEntity.getPinionMovementSpeed`: `clamp(-speed / 512, -0.49, 0.49)`.
    #[must_use]
    pub fn pinion_movement_speed(&self) -> f32 {
        let speed = self.lock_kinetic().effective_speed();
        kinetics::convert_to_linear(-speed).clamp(-MAX_LINEAR_SPEED, MAX_LINEAR_SPEED)
    }

    fn sequenced_distance(&self) -> f64 {
        let data = *self.lock_kinetic();
        match data.sequence {
            Some(seq) if seq.instruction == SequencerInstructions::TurnDistance => {
                seq.effective_value(data.speed)
            }
            _ => -1.0,
        }
    }
}

impl KineticEntity for GantryShaftBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }

    fn speed_changed(&self, world: &Arc<World>, _prev_speed: f32) {
        let state = world.get_block_state_id(&self.position);
        if let Some(facing) = super::facing_of(state) {
            check_attached_carriages(world, &self.position, facing);
        }
    }
}

impl BlockEntity for GantryShaftBlockEntity {
    fn resource_location(&self) -> &'static str {
        GANTRY_SHAFT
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
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, &mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `GantryShaftBlock` (`create:gantry_shaft`).
pub struct GantryShaftBlock;

impl BlockMetadata for GantryShaftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[GANTRY_SHAFT])
    }
}

impl BlockBehaviour for GantryShaftBlock {
    /// `GantryShaftBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let looking = args.player.get_entity().get_facing().to_block_direction();
        let mut facing = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            looking.opposite()
        };
        let clicked_face = args.direction.opposite();
        let behind = args.position.offset(facing.opposite().to_offset());
        let against = args.position.offset(clicked_face.opposite().to_offset());
        let neighbour = if args.world.get_block(&behind).name == GANTRY_SHAFT {
            args.world.get_block_state_id(&behind)
        } else {
            args.world.get_block_state_id(&against)
        };
        if Block::from_state_id(neighbour).name == GANTRY_SHAFT
            && let Some(nf) = super::facing_of(neighbour)
            && nf.to_axis() == facing.to_axis()
        {
            facing = if args.player.get_entity().is_sneaking() {
                nf.opposite()
            } else {
                nf
            };
        }
        let part = compute_part(args.world, args.position, facing);
        let powered = block_receives_redstone_power(args.world, args.position)
            || shaft_chain(args.world, *args.position, facing)
                .into_iter()
                .any(|p| p != *args.position && flag(args.world.get_block_state_id(&p), "powered"));
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("part", part),
                ("powered", bool_str(powered)),
            ],
        )
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let Some(facing) = super::facing_of(args.state_id) else {
            return args.state_id;
        };
        let part = compute_part(args.world, args.position, facing);
        set_props(args.block, args.state_id, &[("part", part)])
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(GantryShaftBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
        let state = args.world.get_block_state_id(args.position);
        if let Some(facing) = super::facing_of(state) {
            // Update neighbours along the shaft line so their `part` converges.
            for dir in [facing, facing.opposite()] {
                let next = args.position.offset(dir.to_offset());
                let (nb, ns) = args.world.get_block_and_state(&next);
                if nb.name == GANTRY_SHAFT && super::facing_of(ns.id) == Some(facing) {
                    let old_part = mods::state_prop(ns.id, "part");
                    let new_part = compute_part(args.world, &next, facing);
                    if old_part != Some(new_part) {
                        let updated = set_props(nb, ns.id, &[("part", new_part)]);
                        args.world
                            .set_block_state(&next, updated, BlockFlags::NOTIFY_ALL);
                        if (old_part != Some("middle") && new_part == "middle")
                            || (old_part == Some("single") && new_part != "single")
                        {
                            check_attached_carriages(args.world, &next, facing);
                        }
                    }
                }
            }
            sync_shaft_chain_power(args.world, *args.position, facing);
            check_attached_carriages(args.world, args.position, facing);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if let Some(facing) = super::facing_of(state) {
            sync_shaft_chain_power(args.world, *args.position, facing);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            if let Some(be) = args.world.get_block_entity(args.position) {
                kinetics::removed(args.world, &be);
            }
            if let Some(facing) = super::facing_of(args.old_state_id) {
                for dir in [facing, facing.opposite()] {
                    let next = args.position.offset(dir.to_offset());
                    let (nb, ns) = args.world.get_block_and_state(&next);
                    if nb.name == GANTRY_SHAFT && super::facing_of(ns.id) == Some(facing) {
                        let new_part = compute_part(args.world, &next, facing);
                        let updated = set_props(nb, ns.id, &[("part", new_part)]);
                        args.world
                            .set_block_state(&next, updated, BlockFlags::NOTIFY_ALL);
                    }
                }
            }
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            let res = wrench::use_on(&args);
            let state = args.world.get_block_state_id(args.position);
            if let Some(facing) = super::facing_of(state) {
                sync_shaft_chain_power(args.world, *args.position, facing);
            }
            return res;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// GantryCarriageBlockEntity & GantryCarriageBlock
// ---------------------------------------------------------------------------

/// Create's `GantryCarriageBlockEntity` (`create:gantry_pinion`).
pub struct GantryCarriageBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    assemble_next_tick: AtomicBool,
    last_exception: Mutex<Option<String>>,
}

impl GantryCarriageBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            assemble_next_tick: AtomicBool::new(false),
            last_exception: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let carriage = Self::new(position);
        *carriage
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        *carriage
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        carriage
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn queue_assembly(&self) {
        self.assemble_next_tick.store(true, Ordering::Relaxed);
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `GantryCarriageBlockEntity.tryAssemble`.
    fn try_assemble(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(carriage_facing) = super::facing_of(state) else {
            return;
        };
        let shaft_pos = self.position.offset(carriage_facing.opposite().to_offset());
        let Some(status) = shaft_status(world, &shaft_pos) else {
            return;
        };
        if !status.can_assemble || status.pinion_speed == 0.0 {
            return;
        }
        let seq_limit = world
            .get_block_entity(&shaft_pos)
            .and_then(|be| {
                be.as_any()
                    .downcast_ref::<GantryShaftBlockEntity>()
                    .map(GantryShaftBlockEntity::sequenced_distance)
            })
            .unwrap_or(-1.0);
        let move_dir = if status.pinion_speed < 0.0 {
            status.facing.opposite()
        } else {
            status.facing
        };
        let gathered = match gather::search_gantry(world, self.position, carriage_facing) {
            Ok(Some(g)) => g,
            Ok(None) => return,
            Err(msg) => {
                *self
                    .last_exception
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(msg);
                self.tell(world);
                return;
            }
        };
        if ControlledContraptionEntity::assemble_gantry(
            world,
            self.position,
            carriage_facing,
            status.facing,
            &gathered,
            move_dir,
            seq_limit,
        )
        .is_some()
        {
            play_named_sound(
                world,
                "create:contraption_assemble",
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.35,
                1.0,
                None,
            );
        }
    }
}

impl KineticEntity for GantryCarriageBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
}

impl BlockEntity for GantryCarriageBlockEntity {
    fn resource_location(&self) -> &'static str {
        GANTRY_PINION_BE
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
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            self.try_assemble(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        super::write_assembly_exception(
            nbt,
            self.last_exception
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_deref(),
        );
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Computes `axis_along_first` for a gantry carriage so its rotation axis is
/// perpendicular to both `carriage_facing` and `shaft_axis`.
fn carriage_along_first(carriage_facing: BlockDirection, shaft_axis: Axis) -> bool {
    let first_axis = crate::mods::create::kinetics::rotation::axis_across(carriage_facing, true);
    first_axis != shaft_axis
}

/// Create's `GantryCarriageBlock` (`create:gantry_carriage`).
pub struct GantryCarriageBlock;

impl BlockMetadata for GantryCarriageBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[GANTRY_CARRIAGE])
    }
}

impl BlockBehaviour for GantryCarriageBlock {
    /// `GantryCarriageBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args.direction.opposite();
        let behind = args.position.offset(facing.opposite().to_offset());
        let (behind_block, behind_state) = args.world.get_block_and_state(&behind);
        let along_first = if behind_block.name == GANTRY_SHAFT
            && let Some(shaft_facing) = super::facing_of(behind_state.id)
        {
            carriage_along_first(facing, shaft_facing.to_axis())
        } else {
            false
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("axis_along_first", bool_str(along_first)),
            ],
        )
    }

    /// `GantryCarriageBlock.canSurvive`: requires a perpendicular gantry shaft behind it.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let Some(facing) = super::facing_of(args.state.id) else {
            return true;
        };
        let behind = args.position.offset(facing.opposite().to_offset());
        let (behind_block, behind_state) = world.get_block_and_state(&behind);
        behind_block.name == GANTRY_SHAFT
            && super::facing_of(behind_state.id).is_some_and(|sf| sf.to_axis() != facing.to_axis())
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let Some(facing) = super::facing_of(args.state_id) else {
            return args.state_id;
        };
        let behind = args.position.offset(facing.opposite().to_offset());
        let (behind_block, behind_state) = args.world.get_block_and_state(&behind);
        if behind_block.name == GANTRY_SHAFT
            && let Some(shaft_facing) = super::facing_of(behind_state.id)
            && shaft_facing.to_axis() != facing.to_axis()
        {
            let along_first = carriage_along_first(facing, shaft_facing.to_axis());
            return set_props(
                args.block,
                args.state_id,
                &[("axis_along_first", bool_str(along_first))],
            );
        }
        args.state_id
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(GantryCarriageBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
        if let Some(be) = args.world.get_block_entity(args.position)
            && let Some(carriage) = be.as_any().downcast_ref::<GantryCarriageBlockEntity>()
        {
            carriage.queue_assembly();
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = args.world.get_block_entity(args.position)
        {
            kinetics::removed(args.world, &be);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.item_stack.is_empty() && !args.player.get_entity().is_sneaking() {
            if let Some(be) = args.world.get_block_entity(args.position)
                && let Some(carriage) = be.as_any().downcast_ref::<GantryCarriageBlockEntity>()
            {
                carriage.queue_assembly();
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gantry_pinion_modifier_matches_create_axes() {
        assert_eq!(
            gantry_pinion_modifier(BlockDirection::East, BlockDirection::Up),
            1.0
        );
        assert_eq!(
            gantry_pinion_modifier(BlockDirection::East, BlockDirection::Down),
            -1.0
        );
        assert_eq!(
            gantry_pinion_modifier(BlockDirection::East, BlockDirection::South),
            -1.0
        );
        assert_eq!(
            gantry_pinion_modifier(BlockDirection::West, BlockDirection::Up),
            -1.0
        );
        assert_eq!(
            gantry_pinion_modifier(BlockDirection::Up, BlockDirection::North),
            -1.0
        );
        assert_eq!(
            gantry_pinion_modifier(BlockDirection::South, BlockDirection::West),
            -1.0
        );
    }
}
