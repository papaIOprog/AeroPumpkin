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

use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId};

use crate::block::entities::BlockEntity;
use crate::world::World;
use crate::world::sublevel::attachment;

/// Whether the block entity can hold a contraption: `IControlContraption`.
pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    bearing::is_controller(entity)
        || propeller::is_controller(entity)
        || elevator::is_controller(entity)
}

/// `IControlContraption.attach`: the controller takes `contraption`, one
/// that found it again after a load, and holds it from now on.
pub(super) fn attach_contraption(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<entity::ControlledContraptionEntity>,
) {
    bearing::attach(world, entity, contraption);
    propeller::attach(world, entity, contraption);
    elevator::attach(world, entity, contraption);
}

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

/// `AssemblyException.write`: saves a contraption assembly error as Create's
/// `LastException` compound (`{ Component: <json> }`).
pub(super) fn write_assembly_exception(
    nbt: &mut pumpkin_nbt::compound::NbtCompound,
    message: Option<&str>,
) {
    let Some(message) = message else {
        return;
    };
    let mut exc = pumpkin_nbt::compound::NbtCompound::new();
    let json = pumpkin_util::serde_json::json!({ "text": message }).to_string();
    exc.put_string("Component", json);
    nbt.put_compound("LastException", exc);
}

/// `AssemblyException.read`: reads `LastException.Component` back as text.
#[must_use]
pub(super) fn read_assembly_exception(nbt: &pumpkin_nbt::compound::NbtCompound) -> Option<String> {
    let exc = nbt.get_compound("LastException")?;
    let raw = exc.get_string("Component")?;
    if let Ok(value) = pumpkin_util::serde_json::from_str::<pumpkin_util::serde_json::Value>(raw)
        && let Some(text) = value.get("text").and_then(|v| v.as_str())
    {
        return Some(text.to_owned());
    }
    Some(raw.to_owned())
}

/// `Direction.get3DDataValue`: down 0, up 1, north 2, south 3, west 4,
/// east 5.
pub(in crate::mods::create) const fn direction_3d(direction: BlockDirection) -> i32 {
    match direction {
        BlockDirection::Down => 0,
        BlockDirection::Up => 1,
        BlockDirection::North => 2,
        BlockDirection::South => 3,
        BlockDirection::West => 4,
        BlockDirection::East => 5,
    }
}

/// `Direction.from3DDataValue`, `None` for a value no direction has.
pub(in crate::mods::create) fn direction_from_3d(value: i32) -> Option<BlockDirection> {
    BlockDirection::all()
        .into_iter()
        .find(|direction| direction_3d(*direction) == value)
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

pub(super) fn direction(value: &str) -> Option<BlockDirection> {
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
