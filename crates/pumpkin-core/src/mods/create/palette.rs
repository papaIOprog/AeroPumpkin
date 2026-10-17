//! Create's palette and building blocks: slabs, stairs, walls, glass panes,
//! metal bars, and connected pillars (`AllPaletteBlocks`, `ConnectedPillarBlock`,
//! `GlassPaneBlock`).
//!
//! Discovered from the installed registry dump by namespace and property
//! signature so every stone, copper, glass and metal variant works on placement
//! and neighbor updates.

use pumpkin_data::block_properties::Axis;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, BlockStateId, HorizontalFacingExt, mods,
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::{
    BlockBehaviour, BlockIsReplacing, BlockMetadata, CanUpdateAtArgs,
    GetStateForNeighborUpdateArgs, OnNeighborUpdateArgs, OnPlaceArgs, PathComputationType,
};
use crate::entity::EntityBase;
use crate::world::World;

/// Collects every loaded `create:` block whose state properties match `exact`
/// (sorted property names).
fn create_blocks_with_props(exact: &[&str]) -> Box<[BlockId]> {
    if !crate::mods::active("create") {
        return Box::new([]);
    }
    let total = mods::block_count();
    let mut ids = Vec::new();
    for raw in usize::from(BlockId::COUNT)..total {
        let Ok(raw_u16) = u16::try_from(raw) else {
            break;
        };
        let Some(id) = BlockId::new(raw_u16) else {
            continue;
        };
        let block = Block::from_id(id);
        if !block.name.starts_with("create:") {
            continue;
        }
        let props = mods::state_props(block.default_state.id);
        if props.len() != exact.len() {
            continue;
        }
        let mut names: Vec<&str> = props.iter().map(|(k, _)| *k).collect();
        names.sort_unstable();
        if names.as_slice() == exact {
            ids.push(id);
        }
    }
    ids.into_boxed_slice()
}

fn set_props(block: &Block, state: BlockStateId, updates: &[(&str, &str)]) -> BlockStateId {
    let props: Vec<(&str, &str)> = mods::state_props(state)
        .iter()
        .map(|(k, v)| {
            let next = updates
                .iter()
                .find(|(uk, _)| uk == k)
                .map_or(*v, |(_, uv)| *uv);
            (*k, next)
        })
        .collect();
    mods::state_with(block, &props).map_or(state, |s| s.id)
}

const fn bool_str(v: bool) -> &'static str {
    if v { "true" } else { "false" }
}

const fn dir_name(d: BlockDirection) -> &'static str {
    match d {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

fn dir_of(name: &str) -> Option<BlockDirection> {
    match name {
        "north" => Some(BlockDirection::North),
        "south" => Some(BlockDirection::South),
        "west" => Some(BlockDirection::West),
        "east" => Some(BlockDirection::East),
        "up" => Some(BlockDirection::Up),
        "down" => Some(BlockDirection::Down),
        _ => None,
    }
}

const fn axis_str(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "x",
        Axis::Y => "y",
        Axis::Z => "z",
    }
}

fn axis_of(name: &str) -> Option<Axis> {
    match name {
        "x" => Some(Axis::X),
        "y" => Some(Axis::Y),
        "z" => Some(Axis::Z),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Slabs (`type`, `waterlogged`).
// ---------------------------------------------------------------------------

/// Create's stone, brick, and copper slabs (`type = bottom | top | double`).
pub struct CreateSlabBlock;

impl BlockMetadata for CreateSlabBlock {
    fn ids() -> Box<[BlockId]> {
        create_blocks_with_props(&["type", "waterlogged"])
    }
}

impl BlockBehaviour for CreateSlabBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        if let BlockIsReplacing::Itself(state_id) = args.replacing {
            return set_props(
                args.block,
                state_id,
                &[("type", "double"), ("waterlogged", "false")],
            );
        }
        let kind = match args.direction {
            BlockDirection::Up => "top",
            BlockDirection::Down => "bottom",
            _ => {
                if args.use_item_on.cursor_pos.y < 0.5 {
                    "bottom"
                } else {
                    "top"
                }
            }
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("type", kind),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn can_update_at(&self, args: CanUpdateAtArgs<'_>) -> bool {
        let current = mods::state_prop(args.state_id, "type");
        let needed = match args.direction {
            BlockDirection::Up => "bottom",
            BlockDirection::Down => "top",
            _ => {
                if args.use_item_on.cursor_pos.y < 0.5 {
                    "top"
                } else {
                    "bottom"
                }
            }
        };
        current == Some(needed)
    }

    fn is_pathfindable(&self, state: &BlockState, computation_type: PathComputationType) -> bool {
        match computation_type {
            PathComputationType::Water => mods::state_prop(state.id, "waterlogged") == Some("true"),
            PathComputationType::Land | PathComputationType::Air => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Stairs (`facing`, `half`, `shape`, `waterlogged`).
// ---------------------------------------------------------------------------

/// Create's stone, brick, and copper stairs.
pub struct CreateStairBlock;

impl BlockMetadata for CreateStairBlock {
    fn ids() -> Box<[BlockId]> {
        create_blocks_with_props(&["facing", "half", "shape", "waterlogged"])
    }
}

fn is_any_stair(block: &Block, state_id: BlockStateId) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_STAIRS)
        || (mods::state_prop(state_id, "shape").is_some()
            && mods::state_prop(state_id, "half").is_some()
            && mods::state_prop(state_id, "facing").is_some())
}

fn stair_facing_and_half(
    block: &Block,
    state_id: BlockStateId,
) -> Option<(BlockDirection, &'static str)> {
    if !is_any_stair(block, state_id) {
        return None;
    }
    if let Some(facing) = mods::state_prop(state_id, "facing").and_then(dir_of)
        && let Some(half) = mods::state_prop(state_id, "half")
    {
        return Some((facing, half));
    }
    let props = block.properties(state_id)?.to_props();
    let facing = props
        .iter()
        .find(|p| p.key_str() == "facing")
        .and_then(|p| dir_of(p.value_str()))?;
    let half = match props.iter().find(|p| p.key_str() == "half")?.value_str() {
        "top" => "top",
        _ => "bottom",
    };
    Some((facing, half))
}

fn compute_stair_shape(
    world: &World,
    pos: &BlockPos,
    facing: BlockDirection,
    half: &str,
) -> &'static str {
    let front_pos = pos.offset(facing.to_offset());
    let (front_block, front_state) = world.get_block_and_state(&front_pos);
    if let Some((front_facing, front_half)) = stair_facing_and_half(front_block, front_state.id)
        && front_half == half
        && front_facing.to_axis() != facing.to_axis()
        && is_different_stair(world, pos, facing, half, front_facing.opposite())
    {
        if front_facing == facing.rotate_counter_clockwise() {
            return "outer_left";
        }
        return "outer_right";
    }

    let back_pos = pos.offset(facing.opposite().to_offset());
    let (back_block, back_state) = world.get_block_and_state(&back_pos);
    if let Some((back_facing, back_half)) = stair_facing_and_half(back_block, back_state.id)
        && back_half == half
        && back_facing.to_axis() != facing.to_axis()
        && is_different_stair(world, pos, facing, half, back_facing)
    {
        if back_facing == facing.rotate_counter_clockwise() {
            return "inner_left";
        }
        return "inner_right";
    }

    "straight"
}

fn is_different_stair(
    world: &World,
    pos: &BlockPos,
    facing: BlockDirection,
    half: &str,
    dir: BlockDirection,
) -> bool {
    let side_pos = pos.offset(dir.to_offset());
    let (block, state) = world.get_block_and_state(&side_pos);
    match stair_facing_and_half(block, state.id) {
        Some((other_facing, other_half)) => other_facing != facing || other_half != half,
        None => true,
    }
}

impl BlockBehaviour for CreateStairBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let half = match args.direction {
            BlockDirection::Up => "top",
            BlockDirection::Down => "bottom",
            _ => {
                if args.use_item_on.cursor_pos.y < 0.5 {
                    "bottom"
                } else {
                    "top"
                }
            }
        };
        let shape = compute_stair_shape(args.world, args.position, facing, half);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", dir_name(facing)),
                ("half", half),
                ("shape", shape),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state_id = args.world.get_block_state_id(args.position);
        let Some(facing) = mods::state_prop(state_id, "facing").and_then(dir_of) else {
            return;
        };
        let Some(half) = mods::state_prop(state_id, "half") else {
            return;
        };
        let new_shape = compute_stair_shape(args.world, args.position, facing, half);
        if mods::state_prop(state_id, "shape") != Some(new_shape) {
            let next = set_props(args.block, state_id, &[("shape", new_shape)]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
    }
}

// ---------------------------------------------------------------------------
// Walls (`east`, `north`, `south`, `up`, `waterlogged`, `west`).
// ---------------------------------------------------------------------------

/// Create's stone and brick walls.
pub struct CreateWallBlock;

impl BlockMetadata for CreateWallBlock {
    fn ids() -> Box<[BlockId]> {
        create_blocks_with_props(&["east", "north", "south", "up", "waterlogged", "west"])
    }
}

fn is_wall_connectable(block: &Block, state: &BlockState, face: BlockDirection) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_WALLS)
        || block.has_tag(&tag::Block::C_GLASS_PANES)
        || block.has_tag(&tag::Block::MINECRAFT_FENCE_GATES)
        || block == &Block::IRON_BARS
        || block.name.ends_with("_wall")
        || block.name.ends_with("_bars")
        || block.name.ends_with("_pane")
        || state.is_side_solid(face)
}

fn compute_wall_state(
    world: &World,
    block: &Block,
    pos: &BlockPos,
    waterlogged: bool,
) -> BlockStateId {
    let above_pos = pos.up();
    let (_, above_state) = world.get_block_and_state(&above_pos);
    let tall = above_state.is_side_solid(BlockDirection::Down);
    let side_val = |dir: BlockDirection| -> &'static str {
        let neighbor_pos = pos.offset(dir.to_offset());
        let (nb, ns) = world.get_block_and_state(&neighbor_pos);
        if is_wall_connectable(nb, ns, dir.opposite()) {
            if tall { "tall" } else { "low" }
        } else {
            "none"
        }
    };
    let n = side_val(BlockDirection::North);
    let s = side_val(BlockDirection::South);
    let e = side_val(BlockDirection::East);
    let w = side_val(BlockDirection::West);
    let straight_ns = n != "none" && s != "none" && e == "none" && w == "none";
    let straight_ew = e != "none" && w != "none" && n == "none" && s == "none";
    let up = tall || !(straight_ns || straight_ew);
    set_props(
        block,
        block.default_state.id,
        &[
            ("north", n),
            ("south", s),
            ("east", e),
            ("west", w),
            ("up", bool_str(up)),
            ("waterlogged", bool_str(waterlogged)),
        ],
    )
}

impl BlockBehaviour for CreateWallBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        compute_wall_state(
            args.world,
            args.block,
            args.position,
            args.replacing.water_source(),
        )
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let waterlogged = mods::state_prop(args.state_id, "waterlogged") == Some("true");
        compute_wall_state(args.world, args.block, args.position, waterlogged)
    }

    fn is_pathfindable(&self, _state: &BlockState, _computation_type: PathComputationType) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Glass panes & metal bars (`east`, `north`, `south`, `waterlogged`, `west`).
// ---------------------------------------------------------------------------

/// Create's glass panes (`*_window_pane`, `*_glass_pane`) and metal bars
/// (`andesite_bars`, `brass_bars`, `copper_bars`).
pub struct CreatePaneBlock;

impl BlockMetadata for CreatePaneBlock {
    fn ids() -> Box<[BlockId]> {
        create_blocks_with_props(&["east", "north", "south", "waterlogged", "west"])
    }
}

fn compute_pane_state(
    world: &World,
    block: &Block,
    pos: &BlockPos,
    waterlogged: bool,
) -> BlockStateId {
    let conn = |dir: BlockDirection| -> &'static str {
        let neighbor_pos = pos.offset(dir.to_offset());
        let (nb, ns) = world.get_block_and_state(&neighbor_pos);
        let connects = nb == block
            || ns.is_side_solid(dir.opposite())
            || nb.has_tag(&tag::Block::C_GLASS_PANES)
            || nb.has_tag(&tag::Block::MINECRAFT_WALLS)
            || nb == &Block::IRON_BARS
            || nb.name.ends_with("_bars")
            || nb.name.ends_with("_pane")
            || nb.name.ends_with("_wall");
        bool_str(connects)
    };
    set_props(
        block,
        block.default_state.id,
        &[
            ("north", conn(BlockDirection::North)),
            ("south", conn(BlockDirection::South)),
            ("east", conn(BlockDirection::East)),
            ("west", conn(BlockDirection::West)),
            ("waterlogged", bool_str(waterlogged)),
        ],
    )
}

impl BlockBehaviour for CreatePaneBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        compute_pane_state(
            args.world,
            args.block,
            args.position,
            args.replacing.water_source(),
        )
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let waterlogged = mods::state_prop(args.state_id, "waterlogged") == Some("true");
        compute_pane_state(args.world, args.block, args.position, waterlogged)
    }

    fn is_pathfindable(&self, _state: &BlockState, _computation_type: PathComputationType) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Connected pillars (`axis`, `east`, `north`, `south`, `west`).
// ---------------------------------------------------------------------------

/// Create's `ConnectedPillarBlock`: rotated along the clicked face's axis and
/// connected with adjacent pillars of the same type and axis.
pub struct CreatePillarBlock;

impl BlockMetadata for CreatePillarBlock {
    fn ids() -> Box<[BlockId]> {
        create_blocks_with_props(&["axis", "east", "north", "south", "west"])
    }
}

/// `ConnectedPillarBlock.connection(Axis, Direction)`.
const fn pillar_connection_key(axis: Axis, side: BlockDirection) -> Option<&'static str> {
    if side.to_axis() as u8 == axis as u8 {
        return None;
    }
    match (axis, side) {
        (Axis::X, BlockDirection::Up) | (Axis::Y | Axis::Z, BlockDirection::East) => Some("east"),
        (Axis::X, BlockDirection::Down) | (Axis::Y | Axis::Z, BlockDirection::West) => Some("west"),
        (Axis::X | Axis::Y, BlockDirection::North) | (Axis::Z, BlockDirection::Up) => Some("north"),
        (Axis::X | Axis::Y, BlockDirection::South) | (Axis::Z, BlockDirection::Down) => {
            Some("south")
        }
        _ => None,
    }
}

fn compute_pillar_state(world: &World, block: &Block, pos: &BlockPos, axis: Axis) -> BlockStateId {
    let mut updates: Vec<(&str, &str)> = vec![
        ("axis", axis_str(axis)),
        ("north", "false"),
        ("south", "false"),
        ("east", "false"),
        ("west", "false"),
    ];
    for side in BlockDirection::all() {
        let Some(key) = pillar_connection_key(axis, side) else {
            continue;
        };
        let (nb, ns) = world.get_block_and_state(&pos.offset(side.to_offset()));
        let connects =
            nb == block && mods::state_prop(ns.id, "axis").and_then(axis_of) == Some(axis);
        if connects && let Some((_, v)) = updates.iter_mut().find(|(k, _)| *k == key) {
            *v = "true";
        }
    }
    set_props(block, block.default_state.id, &updates)
}

impl BlockBehaviour for CreatePillarBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        compute_pillar_state(
            args.world,
            args.block,
            args.position,
            args.direction.to_axis(),
        )
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let axis = mods::state_prop(args.state_id, "axis")
            .and_then(axis_of)
            .unwrap_or(Axis::Y);
        compute_pillar_state(args.world, args.block, args.position, axis)
    }
}

/// Registers all Create palette/building block behaviours.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(CreateSlabBlock);
    blocks.register(CreateStairBlock);
    blocks.register(CreateWallBlock);
    blocks.register(CreatePaneBlock);
    blocks.register(CreatePillarBlock);
}
