//! Create's functional decoration blocks.
//!
//! Covers metal ladders and scaffolding, metal girders and girder-encased
//! shafts, wooden and metal brackets, placards, sliding doors, train
//! trapdoors, cardboard blocks, and copycats (`com.simibubi.create.content.decoration`).

use std::sync::{Arc, Mutex};

use pumpkin_data::FacingExt;
use pumpkin_data::block_properties::Axis;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, BrokenArgs, CanPlaceAtArgs, EmitsRedstonePowerArgs,
    GetRedstonePowerArgs, GetStateForNeighborUpdateArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::contraption::entity::{block_state_to_nbt, nbt_to_block_state};
use crate::mods::create::kinetics;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::world::World;

pub const PLACARD: &str = "create:placard";
pub const SLIDING_DOOR: &str = "create:sliding_door";
pub const COPYCAT: &str = "create:copycat";

const PLACEMENT_ASSIST_RANGE: i32 = 12;

// ---------------------------------------------------------------------------
// Property helpers for modded block states.
// ---------------------------------------------------------------------------

pub(in crate::mods) fn flag(state: BlockStateId, name: &str) -> bool {
    mods::state_prop(state, name) == Some("true")
}

pub(in crate::mods) fn set_flag(
    block: &Block,
    state: BlockStateId,
    name: &str,
    value: bool,
) -> Option<BlockStateId> {
    set_prop(block, state, name, if value { "true" } else { "false" })
}

fn set_prop(block: &Block, state: BlockStateId, name: &str, way: &str) -> Option<BlockStateId> {
    let props: Vec<(&str, &str)> = mods::state_props(state)
        .iter()
        .map(|(k, v)| (*k, if *k == name { way } else { *v }))
        .collect();
    mods::state_with(block, &props).map(|next| next.id)
}

pub(in crate::mods) fn set_props(
    block: &Block,
    state: BlockStateId,
    updates: &[(&str, &str)],
) -> BlockStateId {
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
    mods::state_with(block, &props).map_or(state, |next| next.id)
}

pub(in crate::mods) fn facing_of(state: BlockStateId) -> Option<BlockDirection> {
    let name = mods::state_prop(state, "facing")?;
    BlockDirection::all()
        .into_iter()
        .find(|direction| direction_name(*direction) == name)
}

pub(in crate::mods) const fn direction_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

const fn axis_name(axis: Axis) -> &'static str {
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

fn axis_prop(state: BlockStateId) -> Option<Axis> {
    mods::state_prop(state, "axis").and_then(axis_of)
}

pub(in crate::mods) const fn bool_str(v: bool) -> &'static str {
    if v { "true" } else { "false" }
}

/// `FaceAttachedHorizontalDirectionalBlock.getConnectedDirection`: the way
/// the block points OUT of its support surface.
pub(super) fn connected_direction(state: BlockStateId) -> Option<BlockDirection> {
    let facing = facing_of(state)?;
    match mods::state_prop(state, "face")? {
        "floor" => Some(BlockDirection::Up),
        "ceiling" => Some(BlockDirection::Down),
        _ => Some(facing),
    }
}

fn is_face_sturdy(world: &World, pos: &BlockPos, side: BlockDirection) -> bool {
    world.get_block_state(pos).is_side_solid(side)
}

fn has_collision_shape(world: &World, pos: &BlockPos) -> bool {
    world
        .get_block_state(pos)
        .get_block_collision_shapes()
        .next()
        .is_some()
}

pub(crate) fn is_replaceable(world: &World, pos: &BlockPos) -> bool {
    let (_, state) = world.get_block_and_state(pos);
    state.is_air() || state.replaceable()
}

// ---------------------------------------------------------------------------
// Metal ladders (`MetalLadderBlock`).
// ---------------------------------------------------------------------------

/// Create's `MetalLadderBlock`: a ladder that can hang from another metal
/// ladder directly above it and extends up or down when clicked with a ladder.
pub struct MetalLadderBlock;

impl BlockMetadata for MetalLadderBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &[
                "create:andesite_ladder",
                "create:brass_ladder",
                "create:copper_ladder",
            ],
        )
    }
}

fn is_metal_ladder(block: &Block) -> bool {
    matches!(
        block.name,
        "create:andesite_ladder" | "create:brass_ladder" | "create:copper_ladder"
    )
}

fn ladder_survives(world: &World, pos: &BlockPos, block: &Block, state: BlockStateId) -> bool {
    let Some(facing) = facing_of(state) else {
        return false;
    };
    let behind = pos.offset(facing.opposite().to_offset());
    if is_face_sturdy(world, &behind, facing) {
        return true;
    }
    let above = pos.up();
    let (above_block, above_state) = world.get_block_and_state(&above);
    above_block == block && facing_of(above_state.id) == Some(facing)
}

impl BlockBehaviour for MetalLadderBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let waterlogged = bool_str(args.replacing.water_source());
        if args.direction.is_horizontal() {
            let state = set_props(
                args.block,
                args.block.default_state.id,
                &[
                    ("facing", direction_name(args.direction)),
                    ("waterlogged", waterlogged),
                ],
            );
            if ladder_survives(args.world, args.position, args.block, state) {
                return state;
            }
        }
        for dir in args.player.get_entity().get_entity_facing_order() {
            let dir = dir.to_block_direction();
            if !dir.is_horizontal() {
                continue;
            }
            let state = set_props(
                args.block,
                args.block.default_state.id,
                &[
                    ("facing", direction_name(dir.opposite())),
                    ("waterlogged", waterlogged),
                ],
            );
            if ladder_survives(args.world, args.position, args.block, state) {
                return state;
            }
        }
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", "north"), ("waterlogged", waterlogged)],
        )
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        ladder_survives(world, args.position, args.block, args.state.id)
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if !ladder_survives(args.world, args.position, args.block, args.state_id) {
            return Block::AIR.default_state.id;
        }
        args.state_id
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() || !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(held_block) = Block::from_item_id(args.item_stack.item.id) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if !is_metal_ladder(held_block) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let state = args.world.get_block_state_id(args.position);
        let Some(facing) = facing_of(state) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        // `MetalLadderBlock.PlacementHelper`: looking up extends up, else down.
        let dir = if args.player.get_entity().pitch.load() < 0.0 {
            BlockDirection::Up
        } else {
            BlockDirection::Down
        };
        let mut count = 0i32;
        let mut check = args.position.offset(dir.to_offset());
        while count < PLACEMENT_ASSIST_RANGE {
            let (b, _) = args.world.get_block_and_state(&check);
            if b.name != "ladder" && b.name != "minecraft:ladder" && !is_metal_ladder(b) {
                break;
            }
            count += 1;
            check = check.offset(dir.to_offset());
        }
        if count >= PLACEMENT_ASSIST_RANGE || !is_replaceable(args.world, &check) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let next_state = set_props(
            held_block,
            held_block.default_state.id,
            &[("facing", direction_name(facing)), ("waterlogged", "false")],
        );
        if !ladder_survives(args.world, &check, held_block, next_state) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        args.world
            .set_block_state(&check, next_state, BlockFlags::NOTIFY_ALL);
        args.world.play_sound_fine(
            Sound::BlockCopperPlace,
            SoundCategory::Blocks,
            &check.to_centered_f64(),
            1.0,
            0.8,
        );
        if args.player.gamemode.load() != GameMode::Creative {
            args.item_stack.decrement(1);
        }
        BlockActionResult::SuccessServer
    }
}

// ---------------------------------------------------------------------------
// Metal scaffolding (`MetalScaffoldingBlock`).
// ---------------------------------------------------------------------------

/// Create's `MetalScaffoldingBlock`: self-supporting scaffolding whose
/// `bottom` property reflects whether a block sits beneath it.
pub struct MetalScaffoldingBlock;

impl BlockMetadata for MetalScaffoldingBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &[
                "create:andesite_scaffolding",
                "create:brass_scaffolding",
                "create:copper_scaffolding",
            ],
        )
    }
}

fn is_metal_scaffolding(block: &Block) -> bool {
    matches!(
        block.name,
        "create:andesite_scaffolding" | "create:brass_scaffolding" | "create:copper_scaffolding"
    )
}

fn scaffolding_bottom(world: &World, pos: &BlockPos) -> bool {
    let below = pos.down();
    let (block, _) = world.get_block_and_state(&below);
    !is_metal_scaffolding(block) && !is_face_sturdy(world, &below, BlockDirection::Up)
}

impl BlockBehaviour for MetalScaffoldingBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let bottom = scaffolding_bottom(args.world, args.position);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("bottom", bool_str(bottom)),
                ("distance", "0"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn can_place_at(&self, _args: CanPlaceAtArgs<'_>) -> bool {
        true
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.direction != BlockDirection::Down {
            return args.state_id;
        }
        let bottom = scaffolding_bottom(args.world, args.position);
        set_flag(args.block, args.state_id, "bottom", bottom).unwrap_or(args.state_id)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// Metal girder & girder-encased shaft (`GirderBlock`, `GirderEncasedShaftBlock`).
// ---------------------------------------------------------------------------

const GIRDER_X: &str = "x";
const GIRDER_Z: &str = "z";
const GIRDER_TOP: &str = "top";
const GIRDER_BOTTOM: &str = "bottom";

/// Create's `GirderBlock`.
pub struct MetalGirderBlock;

impl BlockMetadata for MetalGirderBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:metal_girder"])
    }
}

fn is_girder(block: &Block) -> bool {
    matches!(
        block.name,
        "create:metal_girder" | "create:metal_girder_encased_shaft"
    )
}

fn is_encased_shaft(block: &Block) -> bool {
    block.name == "create:metal_girder_encased_shaft"
}

fn is_facing_bracket(world: &World, pos: &BlockPos, towards: BlockDirection) -> bool {
    let Some(entity) = world.get_block_entity(&pos.offset(towards.to_offset())) else {
        return false;
    };
    kinetics::blocks::bracket_of(&entity)
        .and_then(facing_of)
        .is_some_and(|dir| dir == towards)
}

fn can_attach_vertically(
    world: &World,
    pos: &BlockPos,
    state: BlockStateId,
    d: BlockDirection,
) -> bool {
    if axis_prop(state) == Some(Axis::Y) {
        return true;
    }
    let side_pos = pos.offset(d.to_offset());
    let (side_block, side_state) = world.get_block_and_state(&side_pos);
    if is_girder(side_block) {
        return true;
    }
    if mods::state_prop(side_state.id, "up") == Some("true") {
        return true;
    }
    if side_block.name == "chain" || side_block.name == "minecraft:chain" {
        return side_block
            .properties(side_state.id)
            .is_some_and(|p| p.to_props().iter().any(|(k, v)| *k == "axis" && *v == "y"));
    }
    if side_block.name == "lantern" || side_block.name == "minecraft:lantern" {
        let hanging = side_block.properties(side_state.id).is_some_and(|p| {
            p.to_props()
                .iter()
                .any(|(k, v)| *k == "hanging" && *v == "true")
        });
        return (d == BlockDirection::Down) == hanging;
    }
    if side_block.name == PLACARD && connected_direction(side_state.id) == Some(d) {
        return true;
    }
    let attach_face = mods::state_prop(side_state.id, "face");
    if (attach_face == Some("ceiling") && d == BlockDirection::Down)
        || (attach_face == Some("floor") && d == BlockDirection::Up)
    {
        return true;
    }
    is_facing_bracket(world, pos, d)
}

fn girder_update_state(
    world: &World,
    pos: &BlockPos,
    block: &Block,
    state: BlockStateId,
    d: BlockDirection,
) -> BlockStateId {
    let axis = d.to_axis();
    let key = match axis {
        Axis::X => GIRDER_X,
        Axis::Z => GIRDER_Z,
        Axis::Y => {
            if d == BlockDirection::Up {
                GIRDER_TOP
            } else {
                GIRDER_BOTTOM
            }
        }
    };
    if axis == Axis::Y {
        return if can_attach_vertically(world, pos, state, d) {
            set_flag(block, state, key, true).unwrap_or(state)
        } else {
            state
        };
    }
    let side_pos = pos.offset(d.to_offset());
    let (side_block, side_state) = world.get_block_and_state(&side_pos);
    let attach = axis_prop(state) == Some(axis)
        || (is_encased_shaft(side_block) && axis_prop(side_state.id) != Some(axis))
        || (side_block == block && flag(side_state.id, key))
        || (side_block.name == PLACARD && connected_direction(side_state.id) == Some(d))
        || is_facing_bracket(world, pos, d);
    if attach {
        set_flag(block, state, key, true).unwrap_or(state)
    } else {
        state
    }
}

fn girder_connected(
    world: &World,
    pos: &BlockPos,
    block: &Block,
    state: BlockStateId,
    side: BlockDirection,
) -> bool {
    let axis = side.to_axis();
    if block.name == "create:metal_girder"
        && axis != Axis::Y
        && !flag(state, if axis == Axis::X { GIRDER_X } else { GIRDER_Z })
    {
        return false;
    }
    if is_encased_shaft(block) && axis_prop(state) == Some(axis) {
        return false;
    }
    let relative = pos.offset(side.to_offset());
    let (side_block, side_state) = world.get_block_and_state(&relative);
    if side_state.is_air() {
        return false;
    }
    if (side_block.name == PLACARD && connected_direction(side_state.id) == Some(side))
        || is_facing_bracket(world, pos, side)
    {
        return true;
    }
    side_state.is_solid() && side_state.is_side_solid(side.opposite())
}

fn girder_update_shape(
    world: &World,
    pos: &BlockPos,
    block: &Block,
    mut state: BlockStateId,
    direction: BlockDirection,
) -> BlockStateId {
    let axis = direction.to_axis();
    if axis != Axis::Y {
        if axis_prop(state) != Some(axis) {
            let key = if axis == Axis::X { GIRDER_X } else { GIRDER_Z };
            if !girder_connected(world, pos, block, state, direction)
                && !girder_connected(world, pos, block, state, direction.opposite())
            {
                state = set_flag(block, state, key, false).unwrap_or(state);
            }
        }
    } else if axis_prop(state) != Some(Axis::Y) {
        if !has_collision_shape(world, &pos.up()) {
            state = set_flag(block, state, GIRDER_TOP, false).unwrap_or(state);
        }
        if !has_collision_shape(world, &pos.down()) {
            state = set_flag(block, state, GIRDER_BOTTOM, false).unwrap_or(state);
        }
    }
    for d in BlockDirection::all() {
        if d.to_axis() == axis {
            state = girder_update_state(world, pos, block, state, d);
        }
    }
    state
}

impl BlockBehaviour for MetalGirderBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = args.direction.to_axis();
        let mut state = set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("x", bool_str(axis == Axis::X)),
                ("z", bool_str(axis == Axis::Z)),
                ("top", "false"),
                ("bottom", "false"),
                ("axis", axis_name(axis)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        );
        for d in BlockDirection::all() {
            state = girder_update_state(args.world, args.position, args.block, state, d);
        }
        state
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        girder_update_shape(
            args.world,
            args.position,
            args.block,
            args.state_id,
            args.direction,
        )
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if is_item(args.item_stack, "create:shaft") {
            let Some(encased) = Block::from_registry_key("create:metal_girder_encased_shaft")
            else {
                return BlockActionResult::PassToDefaultBlockAction;
            };
            let horizontal = if !flag(state, GIRDER_X) && args.hit.face.to_axis() != Axis::Z {
                Axis::X
            } else {
                Axis::Z
            };
            let next = set_props(
                encased,
                encased.default_state.id,
                &[
                    ("axis", axis_name(horizontal)),
                    ("top", bool_str(flag(state, GIRDER_TOP))),
                    ("bottom", bool_str(flag(state, GIRDER_BOTTOM))),
                    ("waterlogged", bool_str(flag(state, "waterlogged"))),
                ],
            );
            kinetics::switch_to_block_state(args.world, args.position, next);
            args.world.play_sound_fine(
                Sound::BlockNetheriteBlockHit,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                0.5,
                1.25,
            );
            if args.player.gamemode.load() != GameMode::Creative {
                args.item_stack.decrement(1);
            }
            return BlockActionResult::SuccessServer;
        }
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let axis = args.hit.face.to_axis();
            let key = match axis {
                Axis::X => GIRDER_X,
                Axis::Z => GIRDER_Z,
                Axis::Y => return BlockActionResult::Fail,
            };
            if let Some(next) = set_flag(args.block, state, key, !flag(state, key))
                && next != state
            {
                wrench::rotate_sound(args.world, args.position);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                return BlockActionResult::SuccessServer;
            }
            return BlockActionResult::Fail;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `GirderEncasedShaftBlock`.
pub struct GirderEncasedShaftBlock;

impl BlockMetadata for GirderEncasedShaftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:metal_girder_encased_shaft"])
    }
}

impl BlockBehaviour for GirderEncasedShaftBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
            .to_axis();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("axis", axis_name(axis)),
                ("top", "false"),
                ("bottom", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.direction.to_axis() != Axis::Y {
            return args.state_id;
        }
        let key = if args.direction == BlockDirection::Up {
            GIRDER_TOP
        } else {
            GIRDER_BOTTOM
        };
        let mut state = args.state_id;
        if !has_collision_shape(
            args.world,
            &args.position.offset(args.direction.to_offset()),
        ) {
            state = set_flag(args.block, state, key, false).unwrap_or(state);
        }
        if can_attach_vertically(args.world, args.position, state, args.direction) {
            set_flag(args.block, state, key, true).unwrap_or(state)
        } else {
            state
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        let state = args.world.get_block_state_id(args.position);
        let horizontal = axis_prop(state).unwrap_or(Axis::X);
        let Some(girder) = Block::from_registry_key("create:metal_girder") else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let next = set_props(
            girder,
            girder.default_state.id,
            &[
                ("waterlogged", bool_str(flag(state, "waterlogged"))),
                ("x", bool_str(horizontal == Axis::Z)),
                ("z", bool_str(horizontal == Axis::X)),
                (
                    "axis",
                    axis_name(if horizontal == Axis::X {
                        Axis::Z
                    } else {
                        Axis::X
                    }),
                ),
                ("bottom", bool_str(flag(state, GIRDER_BOTTOM))),
                ("top", bool_str(flag(state, GIRDER_TOP))),
            ],
        );
        kinetics::switch_to_block_state(args.world, args.position, next);
        wrench::rotate_sound(args.world, args.position);
        if args.player.gamemode.load() != GameMode::Creative
            && let Some(shaft_item) = Item::from_registry_key("create:shaft")
        {
            offer_or_drop_stack(args.player.as_ref(), ItemStack::new(1, shaft_item));
        }
        BlockActionResult::SuccessServer
    }
}

// ---------------------------------------------------------------------------
// Brackets (`BracketBlock`, `BracketBlockItem`).
// ---------------------------------------------------------------------------

/// Create's `BracketBlock` (`create:wooden_bracket`, `create:metal_bracket`).
pub struct BracketBlock;

impl BlockMetadata for BracketBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:wooden_bracket", "create:metal_bracket"])
    }
}

impl BlockBehaviour for BracketBlock {
    fn can_place_at(&self, _args: CanPlaceAtArgs<'_>) -> bool {
        false
    }
}

/// `BracketBlock.getSuitableBracket`.
#[must_use]
pub fn suitable_bracket(
    bracket_block: &Block,
    target_block: &Block,
    target_state: BlockStateId,
    direction: BlockDirection,
) -> Option<BlockStateId> {
    let (target_axis, kind) =
        if let Some(rot) = kinetics::rotation::rotation(target_block, target_state) {
            let is_simple_shaft = matches!(
                target_block.name,
                "create:shaft"
                    | "create:andesite_encased_shaft"
                    | "create:brass_encased_shaft"
                    | "create:cogwheel"
                    | "create:large_cogwheel"
            );
            if !is_simple_shaft {
                return None;
            }
            let cog = matches!(
                target_block.name,
                "create:cogwheel" | "create:large_cogwheel"
            );
            (rot.axis, if cog { "cog" } else { "shaft" })
        } else if target_block.name == "create:fluid_pipe" {
            let props = mods::state_props(target_state);
            let dirs: Vec<Axis> = BlockDirection::all()
                .into_iter()
                .filter(|d| {
                    props
                        .iter()
                        .any(|(k, v)| *k == direction_name(*d) && *v == "true")
                })
                .map(|d| d.to_axis())
                .collect();
            if dirs.len() != 2 || dirs[0] != dirs[1] {
                return None;
            }
            (dirs[0], "pipe")
        } else {
            return None;
        };
    let axis = direction.to_axis();
    if target_axis == axis {
        return None;
    }
    let along_first = if axis == Axis::Z {
        target_axis == Axis::Y
    } else {
        target_axis == Axis::Z
    };
    mods::state_with(
        bracket_block,
        &[
            ("type", kind),
            ("facing", direction_name(direction)),
            ("axis_along_first", bool_str(!along_first)),
        ],
    )
    .map(|state| state.id)
}

/// Create's `BracketBlockItem`: attaches wooden/metal brackets to shafts and
/// cogwheels (stored in `KineticBlockEntity`'s `Bracket` NBT).
pub struct BracketItem<const METAL: bool>;

impl<const METAL: bool> ItemMetadata for BracketItem<METAL> {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items(
            "create",
            &[if METAL {
                "create:metal_bracket"
            } else {
                "create:wooden_bracket"
            }],
        )
    }
}

impl<const METAL: bool> ItemBehaviour for BracketItem<METAL> {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        clicked_block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() {
            return BlockActionResult::Fail;
        }
        let world = player.world();
        let Some(entity) = world.get_block_entity(&location) else {
            return BlockActionResult::Fail;
        };
        let Some(bracket_block) = Block::from_item_id(item.item.id) else {
            return BlockActionResult::Fail;
        };
        let clicked_state = world.get_block_state_id(&location);
        let suitable =
            suitable_bracket(bracket_block, clicked_block, clicked_state, face).or_else(|| {
                let nearest = player.get_entity().get_entity_facing_order()[0].to_block_direction();
                suitable_bracket(
                    bracket_block,
                    clicked_block,
                    clicked_state,
                    nearest.opposite(),
                )
            });
        let Some(new_bracket) = suitable else {
            return BlockActionResult::SuccessServer;
        };
        let Some((changed, previous)) =
            kinetics::blocks::set_bracket(&world, &entity, Some(new_bracket))
        else {
            return BlockActionResult::Fail;
        };
        if !changed {
            return BlockActionResult::SuccessServer;
        }
        world.play_sound_fine(
            if METAL {
                Sound::BlockMetalPlace
            } else {
                Sound::BlockWoodPlace
            },
            SoundCategory::Blocks,
            &location.to_centered_f64(),
            0.75,
            1.0,
        );
        if player.gamemode.load() != GameMode::Creative {
            item.decrement(1);
            if let Some(prev_state) = previous
                && let Some(prev_item) =
                    Item::from_registry_key(Block::from_state_id(prev_state).name)
            {
                offer_or_drop_stack(player, ItemStack::new(1, prev_item));
            }
        }
        BlockActionResult::SuccessServer
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Placard (`PlacardBlock`, `PlacardBlockEntity`).
// ---------------------------------------------------------------------------

/// Create's `PlacardBlockEntity`: holds one display item and powers redstone
/// for 20 ticks when a player clicks with a matching item.
pub struct PlacardBlockEntity {
    position: BlockPos,
    held: Mutex<ItemStack>,
    powered_ticks: Mutex<i32>,
}

impl PlacardBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            held: Mutex::new(ItemStack::EMPTY.clone()),
            powered_ticks: Mutex::new(0),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let placard = Self::new(position);
        *placard
            .powered_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("PoweredTicks").unwrap_or(0);
        if let Some(item) = nbt.get_compound("Item")
            && let Some(stack) = ItemStack::read_item_stack(item)
        {
            *placard
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = stack;
        }
        placard
    }

    fn held(&self) -> ItemStack {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl BlockEntity for PlacardBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        let mut ticks = self
            .powered_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ticks == 0 {
            return;
        }
        *ticks -= 1;
        if *ticks > 0 {
            return;
        }
        drop(ticks);
        let state = world.get_block_state_id(&self.position);
        if let Some(next) = set_flag(Block::from_state_id(state), state, "powered", false) {
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            update_placard_neighbours(world, &self.position, state);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let held = self.held();
        let mut item = NbtCompound::new();
        if !held.is_empty() {
            held.write_item_stack(&mut item);
        }
        nbt.put_compound("Item", item);
        nbt.put_int(
            "PoweredTicks",
            *self
                .powered_ticks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        PLACARD
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let held = self.held();
        if !held.is_empty() {
            world.drop_stack_at(
                position.to_centered_f64(),
                Vector3::new(0.0, 0.0, 0.0),
                held,
            );
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn update_placard_neighbours(world: &Arc<World>, pos: &BlockPos, state: BlockStateId) {
    world.update_neighbors(pos, None);
    if let Some(connected) = connected_direction(state) {
        world.update_neighbors(&pos.offset(connected.opposite().to_offset()), None);
    }
}

fn placard_can_attach_lenient(world: &World, pos: &BlockPos, state: BlockStateId) -> bool {
    let Some(connected) = connected_direction(state) else {
        return false;
    };
    has_collision_shape(world, &pos.offset(connected.opposite().to_offset()))
}

/// Create's `PlacardBlock`.
pub struct PlacardBlock;

impl BlockMetadata for PlacardBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PLACARD])
    }
}

impl BlockBehaviour for PlacardBlock {
    /// `FaceAttachedHorizontalDirectionalBlock.getStateForPlacement`, with
    /// Create's floor facing turned around.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        // `args.direction` is the clicked face reversed.
        let clicked_face = args.direction.opposite();
        let looking = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let (face, facing) = match clicked_face {
            BlockDirection::Up => ("floor", looking.opposite()),
            BlockDirection::Down => ("ceiling", looking),
            dir => ("wall", dir.opposite()),
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("face", face),
                ("facing", direction_name(facing)),
                ("powered", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        placard_can_attach_lenient(world, args.position, args.state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PlacardBlockEntity::new(*args.position)));
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if !placard_can_attach_lenient(args.world, args.position, args.state_id) {
            return Block::AIR.default_state.id;
        }
        args.state_id
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(placard) = entity.as_any().downcast_ref::<PlacardBlockEntity>() else {
            return BlockActionResult::Fail;
        };
        let state = args.world.get_block_state_id(args.position);
        let held = placard.held();
        let in_hand = args.item_stack.clone();
        if args.player.may_build() && !in_hand.is_empty() && held.is_empty() {
            args.world.play_sound_fine(
                Sound::EntityItemFrameAddItem,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            *placard
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = in_hand.copy_with_count(1);
            if args.player.gamemode.load() != GameMode::Creative {
                args.item_stack.decrement(1);
            }
            placard.tell(args.world);
            return BlockActionResult::SuccessServer;
        }
        if held.is_empty() || in_hand.is_empty() || flag(state, "powered") {
            return BlockActionResult::Fail;
        }
        if !in_hand.are_items_and_components_equal(&held) {
            play_named_sound(
                args.world,
                "create:deny",
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
                None,
            );
            return BlockActionResult::SuccessServer;
        }
        play_named_sound(
            args.world,
            "create:confirm",
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            1.0,
            1.0,
            None,
        );
        if let Some(next) = set_flag(args.block, state, "powered", true) {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            update_placard_neighbours(args.world, args.position, state);
            *placard
                .powered_ticks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = 19;
            placard.tell(args.world);
        }
        BlockActionResult::SuccessServer
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if !args.moved && flag(args.old_state_id, "powered") {
            update_placard_neighbours(args.world, args.position, args.old_state_id);
        }
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if flag(args.state.id, "powered") {
            15
        } else {
            0
        }
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if flag(args.state.id, "powered")
            && connected_direction(args.state.id) == Some(args.direction)
        {
            15
        } else {
            0
        }
    }
}

/// `PlacardBlock.attack`: a left-click on a placard holding an item pops the
/// item back into the player's inventory without breaking the placard.
pub(crate) fn placard_attacked(player: &Arc<Player>, world: &Arc<World>, pos: &BlockPos) -> bool {
    let Some(entity) = world.get_block_entity(pos) else {
        return false;
    };
    let Some(placard) = entity.as_any().downcast_ref::<PlacardBlockEntity>() else {
        return false;
    };
    let held = placard.held();
    if held.is_empty() {
        return false;
    }
    offer_or_drop_stack(player.as_ref(), held);
    *placard
        .held
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = ItemStack::EMPTY.clone();
    world.play_sound_fine(
        Sound::EntityItemFrameRemoveItem,
        SoundCategory::Blocks,
        &pos.to_centered_f64(),
        1.0,
        1.0,
    );
    placard.tell(world);
    true
}

// ---------------------------------------------------------------------------
// Sliding doors (`SlidingDoorBlock`, `SlidingDoorBlockEntity`).
// ---------------------------------------------------------------------------

/// Create's `SlidingDoorBlockEntity`: tracks the closing animation and flips
/// `visible = true` once the door finishes closing so the client renders the
/// static block model.
pub struct SlidingDoorBlockEntity {
    position: BlockPos,
    /// Animation value in `0.0..=1.0`, matching `LerpedFloat` with speed 0.15.
    animation: Mutex<f32>,
    initialized: std::sync::atomic::AtomicBool,
}

impl SlidingDoorBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            animation: Mutex::new(0.0),
            initialized: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl BlockEntity for SlidingDoorBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let block = Block::from_state_id(state);
        if !is_sliding_door(block) {
            return;
        }
        let open = flag(state, "open");
        let target = if open { 1.0f32 } else { 0.0f32 };
        let mut anim = self
            .animation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self
            .initialized
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            // `SlidingDoorBlockEntity`: start animation at the door's saved `open` state.
            *anim = target;
            return;
        }
        let was_settled = (*anim - target).abs() < 1e-4;
        if *anim < target {
            *anim = (*anim + 0.15).min(target);
        } else if *anim > target {
            *anim = (*anim - 0.15).max(target);
        }
        let settled = (*anim - target).abs() < 1e-4;
        drop(anim);
        if !open
            && !was_settled
            && settled
            && !flag(state, "visible")
            && let Some(next) = set_flag(block, state, "visible", true)
        {
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            world.play_sound_fine(
                Sound::BlockIronDoorClose,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.5,
                1.0,
            );
        }
    }

    fn write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn from_nbt(_nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::new(position)
    }

    fn resource_location(&self) -> &'static str {
        SLIDING_DOOR
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        Some(NbtCompound::new())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Create's `SlidingDoorBlock`.
pub struct SlidingDoorBlock;

impl BlockMetadata for SlidingDoorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &[
                "create:andesite_door",
                "create:brass_door",
                "create:copper_door",
                "create:train_door",
                "create:framed_glass_door",
            ],
        )
    }
}

fn is_sliding_door(block: &Block) -> bool {
    matches!(
        block.name,
        "create:andesite_door"
            | "create:brass_door"
            | "create:copper_door"
            | "create:train_door"
            | "create:framed_glass_door"
    )
}

fn sliding_door_hinge(
    world: &World,
    pos: &BlockPos,
    facing: BlockDirection,
    cursor: Vector3<f32>,
) -> &'static str {
    let left_pos = pos.offset(facing.rotate_counter_clockwise().to_offset());
    let right_pos = pos.offset(facing.rotate_clockwise().to_offset());
    let (lb, ls) = world.get_block_and_state(&left_pos);
    let (rb, rs) = world.get_block_and_state(&right_pos);
    let has_left = is_sliding_door(lb) && mods::state_prop(ls.id, "half") == Some("lower");
    let has_right = is_sliding_door(rb) && mods::state_prop(rs.id, "half") == Some("lower");
    let score = -i32::from(ls.is_full_cube())
        - i32::from(world.get_block_state(&left_pos.up()).is_full_cube())
        + i32::from(rs.is_full_cube())
        + i32::from(world.get_block_state(&right_pos.up()).is_full_cube());
    if (!has_left || has_right) && score <= 0 {
        if (!has_right || has_left) && score >= 0 {
            let off = facing.to_offset();
            if (off.x >= 0 || cursor.z > 0.5)
                && (off.x <= 0 || cursor.z < 0.5)
                && (off.z >= 0 || cursor.x < 0.5)
                && (off.z <= 0 || cursor.x > 0.5)
            {
                "left"
            } else {
                "right"
            }
        } else {
            "left"
        }
    } else {
        "right"
    }
}

fn sliding_door_partner(
    world: &World,
    pos: &BlockPos,
    block: &Block,
    state: BlockStateId,
) -> Option<(BlockPos, BlockStateId)> {
    let facing = facing_of(state)?;
    let hinge = mods::state_prop(state, "hinge")?;
    let dir = if hinge == "left" {
        facing.rotate_clockwise()
    } else {
        facing.rotate_counter_clockwise()
    };
    let other_pos = pos.offset(dir.to_offset());
    let (other_block, other_state) = world.get_block_and_state(&other_pos);
    (other_block == block
        && mods::state_prop(other_state.id, "hinge") != Some(hinge)
        && facing_of(other_state.id) == Some(facing)
        && mods::state_prop(other_state.id, "half") == mods::state_prop(state, "half"))
    .then_some((other_pos, other_state.id))
}

fn set_sliding_door_open(
    world: &Arc<World>,
    pos: &BlockPos,
    block: &Block,
    open: bool,
    powered: Option<bool>,
) {
    let state = world.get_block_state_id(pos);
    if Block::from_state_id(state) != block {
        return;
    }
    let lower_pos = if mods::state_prop(state, "half") == Some("upper") {
        pos.down()
    } else {
        *pos
    };
    let upper_pos = lower_pos.up();
    for half_pos in [lower_pos, upper_pos] {
        let s = world.get_block_state_id(&half_pos);
        if Block::from_state_id(s) != block {
            continue;
        }
        let mut updates: Vec<(&str, &str)> = vec![("open", bool_str(open))];
        if open {
            updates.push(("visible", "false"));
        }
        if let Some(p) = powered {
            updates.push(("powered", bool_str(p)));
        }
        let next = set_props(block, s, &updates);
        world.set_block_state(&half_pos, next, BlockFlags::NOTIFY_LISTENERS);
    }
    world.play_sound_fine(
        if open {
            Sound::BlockIronDoorOpen
        } else {
            Sound::BlockIronDoorClose
        },
        SoundCategory::Blocks,
        &lower_pos.to_centered_f64(),
        1.0,
        0.95,
    );
}

impl BlockBehaviour for SlidingDoorBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let hinge = sliding_door_hinge(
            args.world,
            args.position,
            facing,
            args.use_item_on.cursor_pos,
        );
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("half", "lower"),
                ("hinge", hinge),
                ("open", "false"),
                ("powered", "false"),
                ("visible", "true"),
            ],
        )
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.block_accessor
            .get_block_state(&args.position.up())
            .replaceable()
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if mods::state_prop(args.state_id, "half") != Some("lower") {
            return;
        }
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SlidingDoorBlockEntity::new(*args.position)));
        }
        let upper = set_props(args.block, args.state_id, &[("half", "upper")]);
        args.world.set_block_state(
            &args.position.up(),
            upper,
            BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        let new_open = !flag(state, "open");
        let partner = sliding_door_partner(args.world, args.position, args.block, state);
        set_sliding_door_open(args.world, args.position, args.block, new_open, None);
        if let Some((other_pos, other_state)) = partner
            && flag(other_state, "open") != new_open
        {
            set_sliding_door_open(args.world, &other_pos, args.block, new_open, None);
        }
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let lower_pos = if mods::state_prop(state, "half") == Some("upper") {
            args.position.down()
        } else {
            *args.position
        };
        let upper_pos = lower_pos.up();
        let mut powered = block_receives_redstone_power(args.world, &lower_pos)
            || block_receives_redstone_power(args.world, &upper_pos);
        let partner = sliding_door_partner(
            args.world,
            &lower_pos,
            args.block,
            world_state(args.world, &lower_pos),
        );
        if let Some((other_lower, _)) = partner {
            powered |= block_receives_redstone_power(args.world, &other_lower)
                || block_receives_redstone_power(args.world, &other_lower.up());
        }
        let lower_state = args.world.get_block_state_id(&lower_pos);
        if powered == flag(lower_state, "powered") {
            return;
        }
        set_sliding_door_open(args.world, &lower_pos, args.block, powered, Some(powered));
        if let Some((other_lower, _)) = partner {
            set_sliding_door_open(args.world, &other_lower, args.block, powered, Some(powered));
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let is_lower = mods::state_prop(args.state_id, "half") == Some("lower");
        if args.direction.to_axis() == Axis::Y && is_lower == (args.direction == BlockDirection::Up)
        {
            if Block::from_state_id(args.neighbor_state_id) != args.block
                || mods::state_prop(args.neighbor_state_id, "half")
                    == mods::state_prop(args.state_id, "half")
            {
                return Block::AIR.default_state.id;
            }
            let vis = bool_str(flag(args.neighbor_state_id, "visible"));
            return set_prop(args.block, args.state_id, "visible", vis).unwrap_or(args.state_id);
        }
        args.state_id
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        let other_pos = if mods::state_prop(args.state.id, "half") == Some("upper") {
            args.position.down()
        } else {
            args.position.up()
        };
        if args.world.get_block(&other_pos) == args.block {
            args.world.break_block(
                &other_pos,
                Some(args.player),
                BlockFlags::SKIP_DROPS | BlockFlags::NOTIFY_ALL,
            );
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if args.moved {
            return;
        }
        let other_pos = if mods::state_prop(args.old_state_id, "half") == Some("upper") {
            args.position.down()
        } else {
            args.position.up()
        };
        if args.world.get_block(&other_pos) == args.block {
            args.world.break_block(
                &other_pos,
                None,
                BlockFlags::SKIP_DROPS | BlockFlags::NOTIFY_ALL,
            );
        }
    }
}

fn world_state(world: &World, pos: &BlockPos) -> BlockStateId {
    world.get_block_state_id(pos)
}

// ---------------------------------------------------------------------------
// Train & framed glass trapdoors (`TrainTrapdoorBlock`).
// ---------------------------------------------------------------------------

/// Create's `TrainTrapdoorBlock` (`create:train_trapdoor`, `create:framed_glass_trapdoor`).
pub struct TrainTrapdoorBlock;

impl BlockMetadata for TrainTrapdoorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &["create:train_trapdoor", "create:framed_glass_trapdoor"],
        )
    }
}

impl BlockBehaviour for TrainTrapdoorBlock {
    /// `TrapDoorBlock.getStateForPlacement`, which Create's trapdoor keeps.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        // `args.direction` is the clicked face reversed.
        let clicked_face = args.direction.opposite();
        let facing = match clicked_face.to_horizontal_facing() {
            Some(facing) => facing.to_block_direction(),
            None => args
                .player
                .get_entity()
                .get_horizontal_facing()
                .opposite()
                .to_block_direction(),
        };
        let half = match clicked_face {
            BlockDirection::Up => "bottom",
            BlockDirection::Down => "top",
            _ => {
                if args.use_item_on.cursor_pos.y < 0.5 {
                    "bottom"
                } else {
                    "top"
                }
            }
        };
        let powered = block_receives_redstone_power(args.world, args.position);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("half", half),
                ("open", bool_str(powered)),
                ("powered", bool_str(powered)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        let open = !flag(state, "open");
        let Some(next) = set_flag(args.block, state, "open", open) else {
            return BlockActionResult::Pass;
        };
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        args.world.play_block_sound_expect(
            args.player,
            if open {
                Sound::BlockIronTrapdoorOpen
            } else {
                Sound::BlockIronTrapdoorClose
            },
            SoundCategory::Blocks,
            *args.position,
        );
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = block_receives_redstone_power(args.world, args.position);
        if powered == flag(state, "powered") {
            return;
        }
        let next = set_props(
            args.block,
            state,
            &[("powered", bool_str(powered)), ("open", bool_str(powered))],
        );
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        args.world.play_sound_fine(
            if powered {
                Sound::BlockIronTrapdoorOpen
            } else {
                Sound::BlockIronTrapdoorClose
            },
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            1.0,
            1.0,
        );
    }
}

// ---------------------------------------------------------------------------
// Cardboard blocks (`CardboardBlock`).
// ---------------------------------------------------------------------------

/// Create's `CardboardBlock` (`create:cardboard_block`, `create:bound_cardboard_block`).
pub struct CardboardBlock;

impl BlockMetadata for CardboardBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &["create:cardboard_block", "create:bound_cardboard_block"],
        )
    }
}

impl BlockBehaviour for CardboardBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
            .to_axis();
        set_prop(
            args.block,
            args.block.default_state.id,
            "axis",
            axis_name(axis),
        )
        .unwrap_or(args.block.default_state.id)
    }
}

// ---------------------------------------------------------------------------
// Copycats (`CopycatBlock`, `CopycatBlockEntity`).
// ---------------------------------------------------------------------------

/// Create's `CopycatBlockEntity`: remembers the `Material` block state and
/// `Item` consumed so clients render the copycat with that material.
pub struct CopycatBlockEntity {
    position: BlockPos,
    material: Mutex<BlockStateId>,
    consumed: Mutex<ItemStack>,
}

impl CopycatBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        let base = Block::from_registry_key("create:copycat_base")
            .map_or(Block::AIR.default_state.id, |b| b.default_state.id);
        Self {
            position,
            material: Mutex::new(base),
            consumed: Mutex::new(ItemStack::EMPTY.clone()),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let copycat = Self::new(position);
        // `CopycatBlockEntity.read`: missing or unreadable `Material` resets `consumedItem`.
        let Some(mat) = nbt.get_compound("Material") else {
            return copycat;
        };
        let Some(state) = nbt_to_block_state(mat) else {
            return copycat;
        };
        *copycat
            .material
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
        if let Some(item) = nbt.get_compound("Item")
            && let Some(stack) = ItemStack::read_item_stack(item)
        {
            *copycat
                .consumed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = stack;
        }
        copycat
    }

    fn material(&self) -> BlockStateId {
        *self
            .material
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn has_custom_material(&self) -> bool {
        let mat = self.material();
        let name = Block::from_state_id(mat).name;
        name != "create:copycat_base" && name != "air" && name != "minecraft:air"
    }

    fn consumed(&self) -> ItemStack {
        self.consumed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl BlockEntity for CopycatBlockEntity {
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let mut item = NbtCompound::new();
        let consumed = self.consumed();
        if !consumed.is_empty() {
            consumed.write_item_stack(&mut item);
        }
        nbt.put_compound("Item", item);
        if let NbtTag::Compound(mat) = block_state_to_nbt(self.material()) {
            nbt.put_compound("Material", mat);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        COPYCAT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let consumed = self.consumed();
        if !consumed.is_empty() {
            world.drop_stack_at(
                position.to_centered_f64(),
                Vector3::new(0.0, 0.0, 0.0),
                consumed,
            );
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Create's `CopycatStepBlock`, `CopycatPanelBlock`, and `CopycatBarsBlock`.
pub struct CopycatBlock;

impl BlockMetadata for CopycatBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &[
                "create:copycat_step",
                "create:copycat_panel",
                "create:copycat_bars",
            ],
        )
    }
}

impl BlockBehaviour for CopycatBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        match args.block.name {
            "create:copycat_step" => {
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
                set_props(
                    args.block,
                    args.block.default_state.id,
                    &[
                        ("facing", direction_name(facing)),
                        ("half", half),
                        ("waterlogged", bool_str(args.replacing.water_source())),
                    ],
                )
            }
            "create:copycat_panel" => {
                let facing = if args.player.get_entity().is_sneaking() {
                    args.direction.opposite()
                } else {
                    args.direction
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
            "create:copycat_bars" => {
                let facing = args
                    .player
                    .get_entity()
                    .get_horizontal_facing()
                    .to_block_direction();
                set_prop(
                    args.block,
                    args.block.default_state.id,
                    "facing",
                    direction_name(facing),
                )
                .unwrap_or(args.block.default_state.id)
            }
            _ => args.block.default_state.id,
        }
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        // `AllBlockEntityTypes.COPYCAT` covers step and panel only, not `copycat_bars`.
        if args.block.name != "create:copycat_bars"
            && args.world.get_block_entity(args.position).is_none()
        {
            args.world
                .add_block_entity(Arc::new(CopycatBlockEntity::new(*args.position)));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if let Some(entity) = args.world.get_block_entity(args.position)
                && let Some(copycat) = entity.as_any().downcast_ref::<CopycatBlockEntity>()
                && copycat.has_custom_material()
            {
                let consumed = copycat.consumed();
                if args.player.gamemode.load() != GameMode::Creative && !consumed.is_empty() {
                    offer_or_drop_stack(args.player.as_ref(), consumed);
                }
                let base = Block::from_registry_key("create:copycat_base")
                    .map_or(Block::AIR.default_state.id, |b| b.default_state.id);
                *copycat
                    .material
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = base;
                *copycat
                    .consumed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = ItemStack::EMPTY.clone();
                copycat.tell(args.world);
                if args.player.get_entity().is_sneaking() {
                    return wrench::use_on(&args);
                }
                return BlockActionResult::SuccessServer;
            }
            return wrench::use_on(&args);
        }
        if !args.player.may_build() || args.item_stack.is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(mat_block) = Block::from_item_id(args.item_stack.item.id) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if mat_block.name.starts_with("create:copycat_")
            || !mat_block.default_state.is_full_cube()
            || mods::block_has_tag(mat_block, "create:copycat_deny")
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(copycat) = entity.as_any().downcast_ref::<CopycatBlockEntity>() else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if copycat.has_custom_material() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        *copycat
            .material
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mat_block.default_state.id;
        *copycat
            .consumed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            args.item_stack.copy_with_count(1);
        if args.player.gamemode.load() != GameMode::Creative {
            args.item_stack.decrement(1);
        }
        args.world.play_sound_fine(
            Sound::BlockStonePlace,
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            1.0,
            0.75,
        );
        copycat.tell(args.world);
        BlockActionResult::SuccessServer
    }
}

// ---------------------------------------------------------------------------
// Registration & block entity factories.
// ---------------------------------------------------------------------------

/// Registers all functional Create decorative blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(MetalLadderBlock);
    blocks.register(MetalScaffoldingBlock);
    blocks.register(MetalGirderBlock);
    blocks.register(GirderEncasedShaftBlock);
    blocks.register(BracketBlock);
    blocks.register(PlacardBlock);
    blocks.register(SlidingDoorBlock);
    blocks.register(TrainTrapdoorBlock);
    blocks.register(CardboardBlock);
    blocks.register(CopycatBlock);
}

/// Registers Create's decorative items (`BracketBlockItem`).
pub fn register_items(items: &mut crate::item::registry::ItemRegistry) {
    items.register(BracketItem::<true>);
    items.register(BracketItem::<false>);
}

pub(crate) fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        PLACARD => Some(Arc::new(PlacardBlockEntity::new(position))),
        SLIDING_DOOR => Some(Arc::new(SlidingDoorBlockEntity::new(position))),
        COPYCAT => Some(Arc::new(CopycatBlockEntity::new(position))),
        _ => None,
    }
}

pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        PLACARD => Some(Arc::new(PlacardBlockEntity::read(nbt, position))),
        SLIDING_DOOR => Some(Arc::new(SlidingDoorBlockEntity::new(position))),
        COPYCAT => Some(Arc::new(CopycatBlockEntity::read(nbt, position))),
        _ => None,
    }
}
