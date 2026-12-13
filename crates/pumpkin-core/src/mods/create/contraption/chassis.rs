//! Create's chassis, linear and radial.
//!
//! `ChassisBlockEntity` says how far a chassis reaches; the sticky sides of
//! `LinearChassisBlock` and `RadialChassisBlock` take a line or a ball of
//! blocks along. `C:` is `com.simibubi.create.content.contraptions.chassis`.

use std::sync::{Arc, Mutex};

use pumpkin_data::FacingExt;
use pumpkin_data::mods;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockId, BlockState, BlockStateId};
use pumpkin_data::{BlockDirection, block_properties::Axis};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rustc_hash::FxHashSet;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnPlaceArgs, SetValueSettingsArgs,
    UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::world::World;
use crate::world::sublevel::attachment;

pub const CHASSIS: &str = "create:chassis";
/// `CKinetics.maxChassisRange`: Create's default is 16 (initial range 8).
pub const MAX_CHASSIS_RANGE: i32 = 16;

/// `ChassisBlockEntity`: the range its chassis reaches, set on its value
/// box.
pub struct ChassisBlockEntity {
    position: BlockPos,
    /// The scroll value: how many blocks the chassis reaches.
    range: Mutex<i32>,
}

impl ChassisBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            range: Mutex::new(MAX_CHASSIS_RANGE / 2),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let chassis = Self::new(position);
        *chassis
            .range
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("ScrollValue").unwrap_or(MAX_CHASSIS_RANGE / 2);
        chassis
    }

    /// `getRange`.
    pub fn range(&self) -> i32 {
        *self
            .range
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getIncludedBlockPositions`: the blocks the chassis's sticky sides
    /// take along, as a bearing's contraption gathers them.
    pub fn included_block_positions(
        &self,
        world: &Arc<World>,
        position: &BlockPos,
        state: &BlockState,
        block: &Block,
    ) -> Vec<Vector3<i32>> {
        let Some(axis) = axis_of(state.id) else {
            return Vec::new();
        };
        let sticky = |side: BlockDirection| {
            glueable_side(is_radial(block), axis, side)
                .is_some_and(|key| mods::state_prop(state.id, key) == Some("true"))
        };
        if is_radial(block) {
            included_radial(world, position, axis, self.range(), sticky)
        } else {
            included_linear(world, position, axis, self.range(), sticky)
        }
    }
}

/// `getIncludedBlockPositionsLinear`: from each end of the chassis, as far
/// as its range, through what is worth moving and not brittle, and no
/// further than the first block that nothing sticks to.
fn included_linear(
    world: &Arc<World>,
    position: &BlockPos,
    axis: Axis,
    range: i32,
    sticky: impl Fn(BlockDirection) -> bool,
) -> Vec<Vector3<i32>> {
    let positive = positive_of(axis);
    let mut positions = Vec::new();
    for towards in [positive, positive.opposite()] {
        if !sticky(towards) {
            continue;
        }
        for distance in 1..=range {
            let current = position.offset(towards.to_offset() * distance);
            let (block, state) = world.get_block_and_state(&current);
            if !super::movement_necessary(block, state) || attachment::brittle(block, state) {
                break;
            }
            positions.push(current.0);
            if attachment::not_supportive(block, state, towards) {
                break;
            }
        }
    }
    positions
}

/// `getIncludedBlockPositionsRadial`: from each sticky side, every block
/// within the range the side's face reaches, off the chassis's axis.
fn included_radial(
    world: &Arc<World>,
    position: &BlockPos,
    axis: Axis,
    range: i32,
    sticky: impl Fn(BlockDirection) -> bool,
) -> Vec<Vector3<i32>> {
    let mut positions = Vec::new();
    for facing in BlockDirection::all() {
        if facing.to_axis() == axis || !sticky(facing) {
            continue;
        }
        let mut visited = FxHashSet::default();
        let mut frontier = vec![position.offset(facing.to_offset())];
        while let Some(at) = frontier.first().copied() {
            frontier.remove(0);
            let (block, state) = world.get_block_and_state(&at);
            if visited.contains(&at)
                || f64::from((at.0 - position.0).length_squared())
                    > (f64::from(range) + 0.5).powi(2)
                || !super::movement_necessary(block, state)
                || attachment::brittle(block, state)
            {
                continue;
            }
            visited.insert(at);
            if at != *position {
                positions.push(at.0);
            }
            for offset in BlockDirection::all() {
                if offset.to_axis() != axis
                    && (at != *position || offset == facing)
                    && !attachment::not_supportive(block, state, offset)
                {
                    frontier.push(at.offset(offset.to_offset()));
                }
            }
        }
    }
    positions
}

/// `ChassisBlockEntity.collectChassisGroup`: the chassis at `position` and
/// every one joined to it, the way `addAttachedChasses` joins them.
fn chassis_group(world: &Arc<World>, position: &BlockPos) -> Vec<BlockPos> {
    let mut group = vec![*position];
    let mut seen = FxHashSet::from_iter([*position]);
    let mut frontier = vec![*position];
    while let Some(at) = frontier.pop() {
        let (block, state) = world.get_block_and_state(&at);
        let Some(axis) = axis_of(state.id) else {
            continue;
        };
        for side in BlockDirection::all() {
            let next = at.offset(side.to_offset());
            if seen.contains(&next) {
                continue;
            }
            let (next_block, next_state) = world.get_block_and_state(&next);
            let joined = match axis_of(next_state.id) {
                Some(next_axis) if next_axis == axis => match block.name {
                    "create:radial_chassis" => next_block.name == "create:radial_chassis",
                    _ => is_linear(block) && next_block == block,
                },
                _ => false,
            };
            if joined {
                seen.insert(next);
                group.push(next);
                frontier.push(next);
            }
        }
    }
    group
}

/// `BulkScrollValueBehaviour.setValue`: the whole group of joined chassis
/// takes the range the box set on one of them.
fn set_range(world: &Arc<World>, position: &BlockPos, range: i32) {
    for at in chassis_group(world, position) {
        let Some(entity) = world.get_block_entity(&at) else {
            continue;
        };
        let is_chassis = entity
            .as_any()
            .downcast_ref::<ChassisBlockEntity>()
            .is_some_and(|chassis| {
                let mut own = chassis
                    .range
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let changed = *own != range;
                *own = range;
                changed
            });
        if is_chassis {
            world.update_block_entity(&entity);
        }
    }
}

pub(crate) fn axis_of(state: BlockStateId) -> Option<Axis> {
    super::axis_of(mods::state_prop(state, "axis")?)
}

pub(super) fn is_linear(block: &Block) -> bool {
    matches!(
        block.name,
        "create:linear_chassis" | "create:secondary_linear_chassis"
    )
}

pub(super) fn is_radial(block: &Block) -> bool {
    block.name == "create:radial_chassis"
}

/// `AbstractChassisBlock.canStickTo`: a chassis sticks to what touches one
/// of its sticky faces.
pub(super) fn sticks_to(block: &Block, state: BlockStateId, face: BlockDirection) -> bool {
    if !is_linear(block) && !is_radial(block) {
        return false;
    }
    let Some(axis) = axis_of(state) else {
        return false;
    };
    glueable_side(is_radial(block), axis, face)
        .is_some_and(|key| mods::state_prop(state, key) == Some("true"))
}

const fn positive_of(axis: Axis) -> BlockDirection {
    match axis {
        Axis::X => BlockDirection::East,
        Axis::Y => BlockDirection::Up,
        Axis::Z => BlockDirection::South,
    }
}

/// `LinearChassisBlock` and `RadialChassisBlock.getGlueableSide`: the
/// sticky property of the face of a chassis whose axis is `axis`; a linear
/// chassis is sticky at its two ends, a radial one on its four sides.
pub(crate) fn glueable_side(
    radial: bool,
    axis: Axis,
    face: BlockDirection,
) -> Option<&'static str> {
    if !radial {
        return (face.to_axis() == axis).then_some(if is_positive(face) {
            "sticky_top"
        } else {
            "sticky_bottom"
        });
    }
    if face.to_axis() == axis {
        return None;
    }
    Some(match (axis, face) {
        (Axis::X, BlockDirection::North) | (_, BlockDirection::West) => "sticky_west",
        (Axis::X, BlockDirection::South) | (_, BlockDirection::East) => "sticky_east",
        (Axis::X | Axis::Z, BlockDirection::Up) | (Axis::Y, BlockDirection::North) => {
            "sticky_north"
        }
        (Axis::X | Axis::Z, BlockDirection::Down) | (Axis::Y, BlockDirection::South) => {
            "sticky_south"
        }
        // A face along the axis, which the caller has left out.
        _ => return None,
    })
}

pub(crate) const fn is_positive(facing: BlockDirection) -> bool {
    matches!(
        facing,
        BlockDirection::Up | BlockDirection::South | BlockDirection::East
    )
}

impl BlockEntity for ChassisBlockEntity {
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("ScrollValue", self.range());
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        CHASSIS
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

/// Create's `LinearChassisBlock`, a chassis that takes a line of blocks
/// along from each end it is sticky at, and its secondary kind.
pub type LinearChassisBlock = ChassisBlock<false>;
/// Create's `RadialChassisBlock`, a chassis that takes a ball of blocks
/// along from each sticky side.
pub type RadialChassisBlock = ChassisBlock<true>;

/// `AbstractChassisBlock`.
pub struct ChassisBlock<const RADIAL: bool>;

impl BlockMetadata for ChassisBlock<false> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &["create:linear_chassis", "create:secondary_linear_chassis"],
        )
    }
}

impl BlockMetadata for ChassisBlock<true> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:radial_chassis"])
    }
}

impl BlockBehaviour for ChassisBlock<true> {
    /// `RotatedPillarBlock.getStateForPlacement`: along the face clicked.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = super::axis_name(args.direction.to_axis());
        mods::state_with(args.block, &[("axis", axis)])
            .unwrap_or(args.block.default_state)
            .id
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        slime_on::<true>(&args)
    }

    /// `ChassisScrollValueBehaviour`: the value box sets how far the whole
    /// group of chassis reaches.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        set_range_from(&args);
    }
}

impl BlockBehaviour for ChassisBlock<false> {
    /// `LinearChassisBlock.getStateForPlacement`: a chassis placed against
    /// a linear chassis takes its axis; otherwise it lies along the way the
    /// player looks.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let placed_on = args.position.offset(args.direction.opposite().to_offset());
        let (block, state) = args.world.get_block_and_state(&placed_on);
        let axis = if is_linear(block) {
            mods::state_prop(state.id, "axis").unwrap_or("y")
        } else {
            super::axis_name(
                args.player.get_entity().get_entity_facing_order()[0]
                    .to_block_direction()
                    .to_axis(),
            )
        };
        mods::state_with(args.block, &[("axis", axis)])
            .unwrap_or(args.block.default_state)
            .id
    }

    /// `LinearChassisBlock.updateShape`: a side facing a chassis of the
    /// same kind on the same axis is not sticky.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let Some(axis) = axis_of(state) else {
            return;
        };
        let mut props = mods::state_props(state).to_vec();
        let mut changed = false;
        for side in BlockDirection::all() {
            let Some(key) = glueable_side(false, axis, side) else {
                continue;
            };
            let next = args.position.offset(side.to_offset());
            let (block, block_state) = args.world.get_block_and_state(&next);
            if is_linear(block)
                && block == args.block
                && axis_of(block_state.id) == Some(axis)
                && let Some((_, value)) = props.iter_mut().find(|(name, _)| *name == key)
                && *value != "false"
            {
                *value = "false";
                changed = true;
            }
        }
        if changed && let Some(next) = mods::state_with(args.block, &props) {
            args.world
                .set_block_state(args.position, next.id, BlockFlags::NOTIFY_ALL);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        slime_on::<false>(&args)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        set_range_from(&args);
    }
}

fn set_range_from(args: &SetValueSettingsArgs<'_>) {
    if args.behaviour != 0 {
        return;
    }
    // `ChassisScrollValueBehaviour.setValueSettings`: packet values are 0-based.
    let value = (args.settings.value + 1).clamp(1, MAX_CHASSIS_RANGE);
    let changes = args
        .world
        .get_block_entity(args.position)
        .is_some_and(|entity| {
            entity
                .as_any()
                .downcast_ref::<ChassisBlockEntity>()
                .is_some_and(|chassis| chassis.range() != value)
        });
    if changes {
        crate::mods::create::value_settings::feedback_sound(args.world, args.position);
        if args.ctrl_down {
            set_range(args.world, args.position, value);
        } else if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(chassis) = entity.as_any().downcast_ref::<ChassisBlockEntity>()
        {
            *chassis
                .range
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = value;
            args.world.update_block_entity(&entity);
        }
    }
}

/// `AbstractChassisBlock.useItemOn`: slime or glue makes the clicked side
/// sticky, or every side once the clicked one is; an empty hand, sneaking,
/// takes it off.
fn slime_on<const RADIAL: bool>(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if wrench::is_wrench(args.item_stack) {
        return wrench::use_on(args);
    }
    if !args.player.may_build() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let state = args.world.get_block_state_id(args.position);
    let Some(axis) = axis_of(state) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let held = &*args.item_stack;
    let slime = is_item(held, "minecraft:slime_ball") || is_item(held, "create:super_glue");
    let face = *args.hit.face;
    let Some(affected) = glueable_side(RADIAL, axis, face) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let sticky = |key: &str| mods::state_prop(state, key) == Some("true");
    let mut props = mods::state_props(state).to_vec();
    let set = |props: &mut Vec<(&'static str, &'static str)>, key: &'static str, value| {
        if let Some((_, slot)) = props.iter_mut().find(|(name, _)| *name == key) {
            *slot = value;
        }
    };
    if slime && sticky(affected) {
        for side in BlockDirection::all() {
            let Some(key) = glueable_side(RADIAL, axis, side) else {
                continue;
            };
            if !sticky(key) && glue_allowed_on_side::<RADIAL>(args.world, args.position, side) {
                set(&mut props, key, "true");
            }
        }
    } else if (!held.is_empty() || !args.player.get_entity().is_sneaking()) && !slime
        || sticky(affected) == slime
        || !glue_allowed_on_side::<RADIAL>(args.world, args.position, face)
    {
        return BlockActionResult::PassToDefaultBlockAction;
    } else {
        set(&mut props, affected, if slime { "true" } else { "false" });
    }
    let Some(next) = mods::state_with(args.block, &props) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    play_named_sound(
        args.world,
        "create:slime_added",
        SoundCategory::Blocks,
        &args.position.0.to_f64(),
        0.5,
        1.0,
        None,
    );
    args.world
        .set_block_state(args.position, next.id, BlockFlags::NOTIFY_ALL);
    BlockActionResult::Success
}

/// `glueAllowedOnSide`: a linear chassis is not sticky towards a chassis of
/// its kind on its axis; a radial one anywhere.
fn glue_allowed_on_side<const RADIAL: bool>(
    world: &Arc<World>,
    position: &BlockPos,
    side: BlockDirection,
) -> bool {
    if RADIAL {
        return true;
    }
    let (block, state) = world.get_block_and_state(position);
    let (next_block, next_state) = world.get_block_and_state(&position.offset(side.to_offset()));
    !is_linear(next_block) || next_block != block || axis_of(next_state.id) != axis_of(state.id)
}

/// Registers the two chassis blocks, each under its own names.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(ChassisBlock::<false>);
    blocks.register(ChassisBlock::<true>);
}
