//! Create's contraptions.
//!
//! The blocks a bearing takes along, what they become when it places them,
//! and the bearings and chassis that turn and carry them. A contraption is a
//! sub-level turned about its bearing's anchor, as `world::sublevel` turns
//! one. `C:` is `com.simibubi.create.content.contraptions`.

pub mod bearing;
pub mod chassis;
pub mod gather;
pub mod transform;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId};

use crate::world::sublevel::attachment;

/// `BlockMovementChecks.isMovementNecessary` over Simulated's: what
/// Create's `movable_empty_collider` names moves too.
pub(super) fn movement_necessary(block: &Block, state: &BlockState) -> bool {
    attachment::movement_necessary(block, state)
        || mods::block_has_tag(block, "create:movable_empty_collider")
}

pub(super) fn facing_of(state: BlockStateId) -> Option<BlockDirection> {
    mods::state_prop(state, "facing").and_then(direction)
}

pub(super) const fn direction_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

fn direction(value: &str) -> Option<BlockDirection> {
    Some(match value {
        "up" => BlockDirection::Up,
        "down" => BlockDirection::Down,
        "north" => BlockDirection::North,
        "south" => BlockDirection::South,
        "west" => BlockDirection::West,
        "east" => BlockDirection::East,
        _ => return None,
    })
}

pub(super) const fn axis_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "x",
        Axis::Y => "y",
        Axis::Z => "z",
    }
}

pub(super) fn axis_of(value: &str) -> Option<Axis> {
    match value {
        "x" => Some(Axis::X),
        "y" => Some(Axis::Y),
        "z" => Some(Axis::Z),
        _ => None,
    }
}
