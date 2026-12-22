//! Create's contraptions.
//!
//! The blocks a bearing takes along, the `create:stationary_contraption`
//! entity that carries and turns them, what they become when placed, and the
//! bearings and chassis that drive and stick them. `C:` is
//! `com.simibubi.create.content.contraptions`.

pub mod actors;
pub mod bearing;
pub mod cart;
pub mod chassis;
pub mod clockwork;
pub(crate) mod collider;
pub mod controls;
pub mod elevator;
pub mod entity;
pub mod gantry;
pub mod gather;
mod obb;
pub mod piston;
pub mod propeller;
pub mod psi;
pub mod pulley;
pub mod roller;
pub mod seat;
pub mod sticker;
pub mod transform;

use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::world::World;
use crate::world::sublevel::attachment;

/// `IControlContraption.MovementMode`: what a linear actuator (piston or rope
/// pulley) does with its contraption on stopping or reaching an end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MovementMode {
    /// `MOVE_PLACE`: disassemble wherever it stops.
    #[default]
    MovePlace,
    /// `MOVE_PLACE_RETURNED`: disassemble only back at its initial offset.
    MovePlaceReturned,
    /// `MOVE_NEVER_PLACE`: keep the contraption assembled until broken.
    MoveNeverPlace,
}

impl MovementMode {
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::MovePlaceReturned,
            2 => Self::MoveNeverPlace,
            _ => Self::MovePlace,
        }
    }

    #[must_use]
    pub const fn index(self) -> i32 {
        match self {
            Self::MovePlace => 0,
            Self::MovePlaceReturned => 1,
            Self::MoveNeverPlace => 2,
        }
    }
}

/// Creates a contraption block entity of type `kind` at `position`.
#[must_use]
pub(crate) fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        sticker::STICKER => Some(Arc::new(sticker::StickerBlockEntity::new(position))),
        piston::PISTON_BE => Some(Arc::new(piston::MechanicalPistonBlockEntity::new(position))),
        pulley::ROPE_PULLEY => Some(Arc::new(pulley::PulleyBlockEntity::new(position))),
        gantry::GANTRY_SHAFT => Some(Arc::new(gantry::GantryShaftBlockEntity::new(position))),
        gantry::GANTRY_PINION_BE => {
            Some(Arc::new(gantry::GantryCarriageBlockEntity::new(position)))
        }
        controls::CONTRAPTION_CONTROLS => Some(Arc::new(
            controls::ContraptionControlsBlockEntity::new(position),
        )),
        psi::PORTABLE_STORAGE_INTERFACE => Some(Arc::new(
            psi::PortableItemInterfaceBlockEntity::new(position),
        )),
        psi::PORTABLE_FLUID_INTERFACE => Some(Arc::new(
            psi::PortableFluidInterfaceBlockEntity::new(position),
        )),
        roller::MECHANICAL_ROLLER => Some(Arc::new(roller::RollerBlockEntity::new(position))),
        cart::CART_ASSEMBLER => Some(Arc::new(cart::CartAssemblerBlockEntity::new(position))),
        _ => None,
    }
}

/// Loads a contraption block entity of type `kind` from `nbt` at `position`.
#[must_use]
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        sticker::STICKER => Some(Arc::new(sticker::StickerBlockEntity::new(position))),
        piston::PISTON_BE => Some(Arc::new(piston::MechanicalPistonBlockEntity::read(
            nbt, position,
        ))),
        pulley::ROPE_PULLEY => Some(Arc::new(pulley::PulleyBlockEntity::read(nbt, position))),
        gantry::GANTRY_SHAFT => Some(Arc::new(gantry::GantryShaftBlockEntity::read(
            nbt, position,
        ))),
        gantry::GANTRY_PINION_BE => Some(Arc::new(gantry::GantryCarriageBlockEntity::read(
            nbt, position,
        ))),
        controls::CONTRAPTION_CONTROLS => Some(Arc::new(
            controls::ContraptionControlsBlockEntity::read(nbt, position),
        )),
        psi::PORTABLE_STORAGE_INTERFACE => Some(Arc::new(
            psi::PortableItemInterfaceBlockEntity::read(nbt, position),
        )),
        psi::PORTABLE_FLUID_INTERFACE => Some(Arc::new(
            psi::PortableFluidInterfaceBlockEntity::read(nbt, position),
        )),
        roller::MECHANICAL_ROLLER => Some(Arc::new(roller::RollerBlockEntity::read(nbt, position))),
        cart::CART_ASSEMBLER => Some(Arc::new(cart::CartAssemblerBlockEntity::read(
            nbt, position,
        ))),
        _ => None,
    }
}

/// Whether the block entity can hold a contraption: `IControlContraption`.
pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    bearing::is_controller(entity)
        || propeller::is_controller(entity)
        || elevator::is_controller(entity)
        || piston::is_controller(entity)
        || pulley::is_controller(entity)
        || crate::mods::offroad::borehead::is_controller(entity)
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
    piston::attach(world, entity, contraption);
    pulley::attach(world, entity, contraption);
    crate::mods::offroad::borehead::attach(world, entity, contraption);
}

/// `ControlledContraptionEntity.isController`'s question of the block
/// entity at `ControllerRelative`: whether it is a bearing, piston or pulley
/// holding `contraption` (`IControlContraption.isAttachedTo`).
pub(super) fn holds_contraption(
    entity: &dyn BlockEntity,
    contraption: &entity::ControlledContraptionEntity,
) -> bool {
    bearing::holds(entity, contraption)
        || propeller::holds(entity, contraption)
        || elevator::holds(entity, contraption)
        || piston::holds(entity, contraption)
        || pulley::holds(entity, contraption)
        || crate::mods::offroad::borehead::holds(entity, contraption)
}

/// Notifies a contraption's controller when an actor stalls it.
pub(super) fn on_stall(world: &Arc<World>, entity: &dyn BlockEntity) {
    let any = entity.as_any();
    if let Some(b) = any.downcast_ref::<bearing::MechanicalBearingBlockEntity>() {
        b.on_stall(world);
    } else if let Some(e) = any.downcast_ref::<elevator::ElevatorPulleyBlockEntity>() {
        e.on_stall(world);
    } else if let Some(p) = any.downcast_ref::<piston::MechanicalPistonBlockEntity>() {
        p.on_stall(world);
    } else if let Some(p) = any.downcast_ref::<pulley::PulleyBlockEntity>() {
        p.on_stall(world);
    }
}

/// `AssemblyException.write`: saves a contraption assembly error as Create's
/// `LastException` compound (`{ Component: <json> }`).
pub(crate) fn write_assembly_exception(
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
pub(crate) fn read_assembly_exception(nbt: &pumpkin_nbt::compound::NbtCompound) -> Option<String> {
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

pub(crate) fn facing_of(state: BlockStateId) -> Option<BlockDirection> {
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
