//! Create's wrench: how it turns a block's state, and how it takes the
//! block off into the player's inventory. `C:` is
//! `com.simibubi.create.content.equipment.wrench` and
//! `com.simibubi.create.foundation.block`.

use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::registry::BlockActionResult;
use crate::block::{UseWithItemArgs, block_drops};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;
use crate::world::loot::LootContextParameters;

/// Create's wrench, as the clients name it.
pub const WRENCH: &str = "create:wrench";

/// Whether `stack` is the wrench.
#[must_use]
pub fn is_wrench(stack: &ItemStack) -> bool {
    is_item(stack, WRENCH)
}

/// `C:WrenchItem.useOn` on a block with an `onWrenched` of its own.
///
/// A sneaking player takes the block off, anyone else turns it. A block
/// that is wrenched differently, the spring or the altitude sensor, asks
/// for this once its own case is out of the way.
#[must_use]
pub fn use_on(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if !args.player.may_build() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    if args.player.get_entity().is_sneaking() {
        sneaked(
            args.world,
            args.player,
            args.block,
            args.position,
            args.item_stack,
        )
    } else {
        turned(args.world, args.block, args.position, *args.hit.face)
    }
}

/// `C:IWrenchable.onWrenched`: the block's state turned by the wrench on
/// its `targeted` face, when it can live turned.
pub fn turned(
    world: &Arc<World>,
    block: &Block,
    position: &BlockPos,
    targeted: BlockDirection,
) -> BlockActionResult {
    let state = world.get_block_state_id(position);
    let Some(rotated) = rotated(block, state, targeted) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let lives = world.block_registry.can_place_at(
        None,
        Some(world),
        world.as_ref(),
        None,
        block,
        rotated.to_state(),
        position,
        None,
        None,
    );
    if !lives {
        return BlockActionResult::Pass;
    }
    let turned = world.update_from_neighbor_shapes(rotated, position);
    // `KineticBlockEntity.switchToBlockState`, which any block takes.
    super::kinetics::switch_to_block_state(world, position, turned);
    if world.get_block_state_id(position) != state {
        rotate_sound(world, position);
    }
    BlockActionResult::SuccessServer
}

/// `C:IWrenchable.onSneakWrenched`: the wrench takes the block off. The
/// plugins are asked as the `BreakEvent` asks, the drops go into the
/// player's inventory, and nothing is left behind.
pub fn sneaked(
    world: &Arc<World>,
    player: &Arc<Player>,
    block: &Block,
    position: &BlockPos,
    tool: &ItemStack,
) -> BlockActionResult {
    let drops = if player.is_creative() {
        Vec::new()
    } else {
        block_drops(
            world,
            block,
            &LootContextParameters {
                tool: Some(tool.clone()),
                block_state: Some(world.get_block_state(position)),
                position: Some(position.to_f64()),
                killed_by_player: Some(true),
                ..Default::default()
            },
        )
    };
    if world
        .break_block(
            position,
            Some(player),
            BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
        )
        .is_none()
    {
        return BlockActionResult::SuccessServer;
    }
    for stack in drops {
        offer_or_drop_stack(player.as_ref(), stack);
    }
    play_named_sound(
        world,
        "create:wrench_remove",
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        1.0,
        rand::random::<f32>() * 0.5 + 0.5,
        None,
    );
    BlockActionResult::SuccessServer
}

/// `C:IWrenchable.playRotateSound`.
pub fn rotate_sound(world: &World, position: &BlockPos) {
    play_named_sound(
        world,
        "create:wrench_rotate",
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        1.0,
        rand::random::<f32>() + 0.5,
        None,
    );
}

/// `C:IWrenchable.getRotatedBlockState`: the wrench on the `targeted` face
/// turns `state` a quarter of the way around that face's normal.
///
/// From above or below a `facing` turns about the Y axis, and that is all.
/// An `axis` property turns around the face. Any other `facing` only flips
/// `axis_along_first` when it points along the face, since a quarter turn
/// about a face keeps what lies across it across; otherwise it turns once,
/// and never lands on the face it was turned about. A block with none of
/// these stays as it is.
#[must_use]
pub fn rotated(
    block: &Block,
    state: BlockStateId,
    targeted: BlockDirection,
) -> Option<BlockStateId> {
    let props = mods::state_props(state);
    // `StateHolder.hasProperty` goes by a property's name and the class of
    // its values, so every `facing` of directions is Create's
    // `HORIZONTAL_FACING`, and every `axis` of axes its own.
    let around = targeted.to_axis();
    let facing = facing(state);
    if around == Axis::Y
        && let Some(facing) = facing
    {
        return replaced(
            block,
            props,
            "facing",
            direction_name(facing.clockwise_around(around)),
        );
    }
    if let Some(axis) = value(props, "axis") {
        let axis = axis_as_face(axis_of(axis))
            .clockwise_around(around)
            .to_axis();
        return replaced(block, props, "axis", axis_name(axis));
    }
    let Some(facing) = facing else {
        return Some(state);
    };
    if facing.to_axis() == around {
        return value(props, "axis_along_first").map_or(Some(state), |way| {
            replaced(block, props, "axis_along_first", flipped(way))
        });
    }
    replaced(
        block,
        props,
        "facing",
        direction_name(facing.clockwise_around(around)),
    )
}

/// `state` with its property `name` set to `way`; `None` when no state of
/// the block has the result.
fn replaced(
    block: &Block,
    props: &'static [(&'static str, &'static str)],
    name: &'static str,
    way: &'static str,
) -> Option<BlockStateId> {
    let next: Vec<(&str, &str)> = props
        .iter()
        .map(|(key, value)| (*key, if *key == name { way } else { *value }))
        .collect();
    mods::state_with(block, &next).map(|state| state.id)
}

/// What `props` say of `name`.
fn value(props: &'static [(&'static str, &'static str)], name: &str) -> Option<&'static str> {
    props
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| *value)
}

/// A boolean property's other value, as `StateHolder.cycle` gives it.
fn flipped(way: &'static str) -> &'static str {
    if way == "true" { "false" } else { "true" }
}

/// What an `axis` property's name says.
fn axis_of(name: &str) -> Axis {
    match name {
        "x" => Axis::X,
        "z" => Axis::Z,
        _ => Axis::Y,
    }
}

const fn axis_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "x",
        Axis::Y => "y",
        Axis::Z => "z",
    }
}

/// `C:VoxelShaper.axisAsFace`: the positive direction of `axis`.
const fn axis_as_face(axis: Axis) -> BlockDirection {
    match axis {
        Axis::X => BlockDirection::East,
        Axis::Y => BlockDirection::Up,
        Axis::Z => BlockDirection::South,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state of the test profile's block `name`, with `props`.
    fn state(name: &str, props: &[(&str, &str)]) -> (&'static Block, BlockStateId) {
        crate::mods::profile::tests::install_test_profile();
        let block = Block::from_registry_key(name).expect("block");
        let state = mods::state_with(block, props).expect("state");
        (block, state.id)
    }

    /// What `state`'s property `name` says.
    fn prop(name: &str, state: BlockStateId) -> &'static str {
        mods::state_prop(state, name).expect("property")
    }

    #[test]
    fn the_wrench_turns_a_facing_around_the_face_and_flips_it_along_the_face() {
        let (block, north) = state(
            "simulated:velocity_sensor",
            &[
                ("facing", "north"),
                ("axis_along_first", "false"),
                ("powered", "0"),
            ],
        );
        // From above the facing turns once, and nothing else.
        let above = rotated(block, north, BlockDirection::Up).expect("turned");
        assert_eq!(prop("facing", above), "east");
        assert_eq!(prop("axis_along_first", above), "false");
        assert_eq!(prop("powered", above), "0");
        // From the north, where it already points, only the bar's way flips.
        let along = rotated(block, north, BlockDirection::North).expect("turned");
        assert_eq!(prop("facing", along), "north");
        assert_eq!(prop("axis_along_first", along), "true");
        // From the east it turns down, and the bar keeps its way.
        let sideways = rotated(block, north, BlockDirection::East).expect("turned");
        assert_eq!(prop("facing", sideways), "down");
        assert_eq!(prop("axis_along_first", sideways), "false");
    }

    #[test]
    fn the_wrench_turns_an_axis_from_above_and_leaves_the_rest() {
        // A gimbal sensor's axis turns from above or below, and only then.
        let (gimbal, east_west) = state("simulated:gimbal_sensor", &[("axis", "x")]);
        let north_south = rotated(gimbal, east_west, BlockDirection::Down).expect("turned");
        assert_eq!(prop("axis", north_south), "z");
        assert_eq!(
            rotated(gimbal, east_west, BlockDirection::East),
            Some(east_west)
        );
        let stone = Block::STONE.default_state.id;
        assert_eq!(
            rotated(&Block::STONE, stone, BlockDirection::Up),
            Some(stone)
        );
    }
}
