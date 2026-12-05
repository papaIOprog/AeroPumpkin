//! Create's contraptions.
//!
//! The blocks a bearing takes along, the `create:stationary_contraption`
//! entity that carries and turns them, what they become when placed, and the
//! bearings and chassis that drive and stick them. `C:` is
//! `com.simibubi.create.content.contraptions`.

pub mod actors;
pub mod bearing;
pub mod chassis;
pub mod clockwork;
pub(crate) mod collider;
pub mod elevator;
pub mod entity;
pub mod gather;
mod obb;
pub mod propeller;
pub mod seat;
pub mod transform;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId};

use crate::block::entities::BlockEntity;
use crate::world::sublevel::attachment;

/// `ControlledContraptionEntity.isController`'s question of the block
/// entity at `ControllerRelative`: whether it is a bearing or pulley
/// holding `contraption` (`IBearingBlockEntity.isAttachedTo`).
pub(super) fn holds_contraption(
    entity: &dyn BlockEntity,
    contraption: &entity::ControlledContraptionEntity,
) -> bool {
    bearing::holds(entity, contraption)
        || propeller::holds(entity, contraption)
        || elevator::holds(entity, contraption)
}

/// `Direction.get3DDataValue`: down 0, up 1, north 2, south 3, west 4,
/// east 5.
pub(super) const fn direction_3d(direction: BlockDirection) -> i32 {
    match direction {
        BlockDirection::Down => 0,
        BlockDirection::Up => 1,
        BlockDirection::North => 2,
        BlockDirection::South => 3,
        BlockDirection::West => 4,
        BlockDirection::East => 5,
    }
}

/// `BlockMovementChecks.isMovementNecessary` over Simulated's: what
/// Create's `movable_empty_collider` names moves too.
pub(super) fn movement_necessary(block: &Block, state: &BlockState) -> bool {
    attachment::movement_necessary(block, state)
        || mods::block_has_tag(block, "create:movable_empty_collider")
}

pub(super) fn facing_of(state: BlockStateId) -> Option<BlockDirection> {
    mods::state_prop(state, "facing").and_then(direction)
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
