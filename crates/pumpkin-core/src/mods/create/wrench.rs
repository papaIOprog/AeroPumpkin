//! Create's wrench: how it turns a block's state, and how it takes the
//! block off into the player's inventory. `C:` is
//! `com.simibubi.create.content.equipment.wrench` and
//! `com.simibubi.create.foundation.block`.

use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::registry::BlockActionResult;
use crate::block::{UseWithItemArgs, block_drops};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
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

/// Create's `WrenchItem`.
///
/// A wrenchable block's wrench handling runs from the item, so it also runs
/// where vanilla keeps the block's own use from a sneaking player with
/// something in hand (`ServerPlayerGameMode.useItemOn`).
pub struct WrenchItem;

impl ItemMetadata for WrenchItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[WRENCH])
    }
}

impl ItemBehaviour for WrenchItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        cursor_pos: Vector3<f32>,
        block: &Block,
        server: &crate::server::Server,
    ) -> BlockActionResult {
        // Only a sneaking player's use comes this far: anyone else's turned
        // the block through its own use already.
        if !player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let world = player.world();
        let Some(player) = world.get_player_by_uuid(player.gameprofile.id) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let hit = crate::block::BlockHitResult {
            face: &face,
            cursor_pos: &cursor_pos,
        };
        world.block_registry.use_with_item(
            block,
            &player,
            &location,
            &hit,
            item,
            &EquipmentSlot::MAIN_HAND,
            server,
            &world,
        )
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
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
    if !lives(world, block, rotated, position) {
        return BlockActionResult::Pass;
    }
    // `updateAfterWrenched`: the turned block takes its neighbours' shapes.
    let turned = world.update_from_neighbor_shapes(rotated, position);
    apply(world, block, position, state, turned)
}

/// Whether `state` of `block` can live at `position`, as `onWrenched` asks
/// before it turns a block.
pub fn lives(world: &Arc<World>, block: &Block, state: BlockStateId, position: &BlockPos) -> bool {
    world.block_registry.can_place_at(
        None,
        Some(world),
        world.as_ref(),
        None,
        block,
        state.to_state(),
        position,
        None,
        None,
    )
}

/// The end of `IWrenchable.onWrenched`: the block that was `before` becomes
/// `next`, and the turning is heard when it changed.
pub fn apply(
    world: &Arc<World>,
    _block: &Block,
    position: &BlockPos,
    before: BlockStateId,
    next: BlockStateId,
) -> BlockActionResult {
    // `KineticBlockEntity.switchToBlockState`, which any block takes.
    super::kinetics::switch_to_block_state(world, position, next);
    if world.get_block_state_id(position) != before {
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
/// From above or below a `facing` turns about the Y axis, and a block with
/// an `axis_along_first` turns its bar with it. An `axis` property turns
/// around the face, unless the dump lists it for a block whose axis is
/// Create's `HORIZONTAL_AXIS`, which only turns from above. The two ends'
/// shafts of an encased cogwheel swap as the quarter turn asks. Any other
/// `facing` only flips `axis_along_first` when it points along the face,
/// since a quarter turn about a face keeps what lies across it across;
/// otherwise it turns once, and never lands on the face it was turned
/// about. A block with none of these stays as it is.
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
        return replaced_all(
            block,
            props,
            &[
                ("facing", direction_name(facing.clockwise_around(around))),
                (
                    "axis_along_first",
                    value(props, "axis_along_first").map_or("", flipped),
                ),
            ],
        );
    }
    if let Some(axis) = value(props, "axis") {
        if super::kinetics::rotation::has_horizontal_axis(block) && around != Axis::Y {
            return Some(state);
        }
        let turned = axis_as_face(axis_of(axis))
            .clockwise_around(around)
            .to_axis();
        let (top, bottom) = (value(props, "top_shaft"), value(props, "bottom_shaft"));
        // `EncasedCogwheelBlock.swapShaftsForRotation`, a quarter turn.
        let swaps = top.is_some()
            && bottom.is_some()
            && matches!(
                (around, axis_of(axis)),
                (Axis::X, Axis::Y) | (Axis::Y, Axis::Z) | (Axis::Z, Axis::X)
            );
        return replaced_all(
            block,
            props,
            &[
                ("axis", axis_name(turned)),
                (
                    "top_shaft",
                    top.map_or("", |top| if swaps { flipped(top) } else { top }),
                ),
                (
                    "bottom_shaft",
                    bottom.map_or("", |bottom| if swaps { flipped(bottom) } else { bottom }),
                ),
            ],
        );
    }
    let Some(facing) = facing else {
        return Some(state);
    };
    if facing.to_axis() == around {
        return value(props, "axis_along_first").map_or(Some(state), |way| {
            replaced_all(block, props, &[("axis_along_first", flipped(way))])
        });
    }
    replaced_all(
        block,
        props,
        &[
            ("facing", direction_name(facing.clockwise_around(around))),
            (
                "axis_along_first",
                value(props, "axis_along_first")
                    .map_or("", |way| if around == Axis::Y { flipped(way) } else { way }),
            ),
        ],
    )
}

/// `state` with its properties set as `changes` says, where it has them;
/// `None` when no state of the block has the result.
fn replaced_all(
    block: &Block,
    props: &'static [(&'static str, &'static str)],
    changes: &[(&str, &str)],
) -> Option<BlockStateId> {
    let next: Vec<(&str, &str)> = props
        .iter()
        .map(|(key, value)| {
            (
                *key,
                changes
                    .iter()
                    .find(|(name, _)| name == key)
                    .map_or(*value, |(_, way)| *way),
            )
        })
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
        // From above the facing turns once, and the bar's way turns with it.
        let above = rotated(block, north, BlockDirection::Up).expect("turned");
        assert_eq!(prop("facing", above), "east");
        assert_eq!(prop("axis_along_first", above), "true");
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
    fn the_wrench_turns_an_encased_cogwheel_and_swaps_its_shafts_as_the_turn_does() {
        let (block, top_shaft) = state(
            "create:andesite_encased_cogwheel",
            &[
                ("axis", "y"),
                ("top_shaft", "true"),
                ("bottom_shaft", "false"),
            ],
        );
        // From above the axis stays and so do the shafts.
        let above = rotated(block, top_shaft, BlockDirection::Up).expect("turned");
        assert_eq!(prop("axis", above), "y");
        assert_eq!(prop("top_shaft", above), "true");
        assert_eq!(prop("bottom_shaft", above), "false");
        // From the east the axis turns to Z, and what was the top shaft is
        // now the bottom one.
        let sideways = rotated(block, top_shaft, BlockDirection::East).expect("turned");
        assert_eq!(prop("axis", sideways), "z");
        assert_eq!(prop("top_shaft", sideways), "false");
        assert_eq!(prop("bottom_shaft", sideways), "true");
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
