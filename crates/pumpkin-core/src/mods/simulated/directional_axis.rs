//! Simulated's `AbstractDirectionalAxisBlock`: a block with a `facing` and
//! an `axis_along_first`, which together say which way a bar through it
//! runs.
//!
//! Handles, the velocity sensor and the rope blocks are one. `S:` is
//! `dev.simulated_team.simulated.content.blocks.util`.

use pumpkin_data::block_properties::Axis;
use pumpkin_data::block_properties::HorizontalFacing;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockDirection, BlockStateId, HorizontalFacingExt};

/// `AbstractDirectionalAxisBlock.getStateForPlacement`.
///
/// The block faces the `points` face, and its bar runs along the first
/// coordinate, by which way the face or the player faces, unless `sneaking`
/// swaps that. Its other properties stay as the default state has them.
#[must_use]
pub fn placed(
    block: &Block,
    points: BlockDirection,
    player: HorizontalFacing,
    sneaking: bool,
) -> Option<&'static pumpkin_data::BlockState> {
    let along_first = if points.is_horizontal() {
        points.to_axis() == Axis::Z
    } else {
        player.to_block_direction().to_axis() == Axis::Z
    };
    let along_first = sneaking != along_first;
    let mut props: Vec<(&str, &str)> = mods::state_props(block.default_state.id).to_vec();
    for (name, value) in [
        ("facing", direction_name(points)),
        (
            "axis_along_first",
            if along_first { "true" } else { "false" },
        ),
    ] {
        match props.iter_mut().find(|(key, _)| *key == name) {
            Some(slot) => slot.1 = value,
            None => props.push((name, value)),
        }
    }
    mods::state_with(block, &props)
}

/// The way a state's `facing` property points, as a direction.
#[must_use]
pub fn facing(state: BlockStateId) -> Option<BlockDirection> {
    let name = mods::state_prop(state, "facing")?;
    BlockDirection::all()
        .into_iter()
        .find(|direction| direction_name(*direction) == name)
}

/// `AbstractDirectionalAxisBlock.getAxis`: the axis of the bar the
/// `facing` and `axis_along_first` of a state describe.
///
/// On the floor or the ceiling the bar runs along the first coordinate,
/// east, or the second, south. On a wall it stands upright where the first
/// coordinate is up, the east and west walls with `axis_along_first`, and
/// otherwise lies across the way the wall faces.
#[must_use]
pub fn axis(facing: BlockDirection, along_first: bool) -> Axis {
    if facing.is_horizontal() {
        let upright = along_first != (facing.to_offset().x == 0);
        if upright {
            Axis::Y
        } else {
            facing.rotate_clockwise().to_axis()
        }
    } else if along_first {
        Axis::X
    } else {
        Axis::Z
    }
}

/// `AbstractDirectionalAxisBlock.getDirectionOfAxis`: the positive
/// direction of the bar's axis.
#[must_use]
pub fn axis_direction(facing: BlockDirection, along_first: bool) -> BlockDirection {
    match axis(facing, along_first) {
        Axis::X => BlockDirection::East,
        Axis::Y => BlockDirection::Up,
        Axis::Z => BlockDirection::South,
    }
}

/// The way `direction` points, as a state's `facing` names it.
#[must_use]
pub const fn direction_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

/// The state of `block` that is `state` with its property `name` set to
/// `way`.
#[must_use]
pub fn with(block: &Block, state: BlockStateId, name: &str, way: &str) -> Option<BlockStateId> {
    let next: Vec<(&str, &str)> = mods::state_props(state)
        .iter()
        .map(|(key, value)| (*key, if *key == name { way } else { *value }))
        .collect();
    mods::state_with(block, &next).map(|state| state.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_runs_along_the_way_the_block_and_its_state_say() {
        // On the floor and the ceiling the first coordinate is east, the
        // second south.
        assert_eq!(axis(BlockDirection::Up, true), Axis::X);
        assert_eq!(axis(BlockDirection::Down, false), Axis::Z);
        // On the north wall the first coordinate is east, so the bar lies
        // along it, and stands upright without it; on the east wall the
        // first coordinate is up.
        assert_eq!(axis(BlockDirection::North, true), Axis::X);
        assert_eq!(axis(BlockDirection::North, false), Axis::Y);
        assert_eq!(axis(BlockDirection::East, true), Axis::Y);
        assert_eq!(axis(BlockDirection::East, false), Axis::Z);
        assert_eq!(
            axis_direction(BlockDirection::Up, false),
            BlockDirection::South
        );
    }

    #[test]
    fn a_block_with_more_properties_keeps_their_defaults_when_placed() {
        // The velocity sensor has a `powered` property of its own: placing
        // it sets the facing and the bar's way, and leaves that at rest.
        crate::mods::profile::tests::install_test_profile();
        let block = Block::from_registry_key("simulated:velocity_sensor").expect("sensor");
        let state =
            placed(block, BlockDirection::Down, HorizontalFacing::East, false).expect("state");
        assert_eq!(facing(state.id), Some(BlockDirection::Down));
        assert_eq!(
            mods::state_prop(state.id, "axis_along_first"),
            Some("false")
        );
        assert_eq!(mods::state_prop(state.id, "powered"), Some("0"));
    }
}
