//! The block side of the kinetics, `IRotate`, and `RotationPropagator`,
//! which spreads a generator's speed through the blocks that connect to it.

use std::collections::VecDeque;
use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::mods::{self, state_prop};
use pumpkin_data::{Block, BlockDirection, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::{self as kinetics, MAX_FLICKER_SCORE, MAX_ROTATION_SPEED, is_source};
use crate::block::entities::BlockEntity;
use crate::mods::simulated::directional_axis::facing;
use crate::world::World;

/// `IRotate` of a ported kinetic block, as its state has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rotation {
    /// `getRotationAxis`.
    pub axis: Axis,
    /// `hasShaftTowards`.
    pub shafts: Shafts,
    pub cog: Cog,
}

/// Which faces of a block carry a shaft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shafts {
    /// Every face on the axis: shafts, cogwheels, clutches, gearshifts.
    AlongAxis,
    /// Every face off the axis: a gearbox.
    OffAxis,
    /// The face it looks at: a creative motor.
    Towards,
    /// The face it looks away from: a drill, a saw on a wall.
    Behind,
    /// Along the axis, where the segment has a shaft: a belt's ends and
    /// pulleys.
    Belt,
    /// The face below: a turntable.
    Down,
    /// The face above: a smart propeller hanging from the ceiling.
    Up,
    /// Only the clockwise horizontal face (`facing.clockwise_around(Y)`): a hose pulley.
    Clockwise,
    /// Along the axis, where the state's `top_shaft` and `bottom_shaft` say
    /// so: an encased cogwheel.
    EncasedCog,
    /// No shaft on any face, driven only through its cogwheel teeth (mechanical arm).
    None,
}

/// `ICogWheel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cog {
    None,
    Small,
    Large,
}

impl Rotation {
    /// `hasShaftTowards`.
    #[must_use]
    pub fn has_shaft_towards(self, state: BlockStateId, face: BlockDirection) -> bool {
        match self.shafts {
            Shafts::AlongAxis => face.to_axis() == self.axis,
            Shafts::OffAxis => face.to_axis() != self.axis,
            Shafts::Towards => facing(state) == Some(face),
            Shafts::Behind => facing(state) == Some(face.opposite()),
            Shafts::Belt => {
                face.to_axis() == self.axis
                    && pumpkin_data::mods::state_prop(state, "part") != Some("middle")
            }
            Shafts::Down => face == BlockDirection::Down,
            Shafts::Up => face == BlockDirection::Up,
            Shafts::Clockwise => facing(state).map(|f| f.clockwise_around(Axis::Y)) == Some(face),
            Shafts::EncasedCog => {
                face.to_axis() == self.axis
                    && pumpkin_data::mods::state_prop(
                        state,
                        if along(self.axis, face.to_offset()) > 0 {
                            "top_shaft"
                        } else {
                            "bottom_shaft"
                        },
                    ) == Some("true")
            }
            Shafts::None => false,
        }
    }
}

/// `IRotate` of the ported kinetic blocks, by name; `None` for any other.
#[must_use]
pub fn rotation(block: &Block, state: BlockStateId) -> Option<Rotation> {
    if let Some(rotation) = rotation_of_state(block, state) {
        return Some(rotation);
    }
    // Aeronautics' envelope-encased shafts are Create's `EncasedShaftBlock`.
    if crate::mods::aeronautics::envelope::is_encased_shaft(block.name) {
        return axis_prop(state).map(|axis| Rotation {
            axis,
            shafts: Shafts::AlongAxis,
            cog: Cog::None,
        });
    }
    let (shafts, cog) = match block.name {
        "create:shaft"
        | "create:powered_shaft"
        | "create:flywheel"
        | "create:andesite_encased_shaft"
        | "create:brass_encased_shaft"
        | "create:metal_girder_encased_shaft"
        | "create:clutch"
        | "create:gearshift"
        | "create:crushing_wheel"
        | "create:large_water_wheel"
        // `ChainDriveBlock` and `HorizontalAxisKineticBlock`: the axis of
        // their shafts.
        | "create:encased_chain_drive"
        | "create:adjustable_chain_gearshift"
        | "create:rotation_speed_controller"
        | "create:rope_pulley"
        // Simulated's `AugerShaftBlock`, a `RotatedPillarKineticBlock`.
        | "simulated:auger_shaft"
        // Its `AnalogTransmissionBlock`, whose cogwheel is the second cell.
        | "simulated:analog_transmission" => (Shafts::AlongAxis, Cog::None),
        // The `AugerCogBlock` on it is a small cogwheel.
        "create:cogwheel" | "simulated:auger_cog" => (Shafts::AlongAxis, Cog::Small),
        "create:large_cogwheel" => (Shafts::AlongAxis, Cog::Large),
        "create:andesite_encased_cogwheel" | "create:brass_encased_cogwheel" => {
            (Shafts::EncasedCog, Cog::Small)
        }
        "create:andesite_encased_large_cogwheel" | "create:brass_encased_large_cogwheel" => {
            (Shafts::EncasedCog, Cog::Large)
        }
        "create:gearbox" => (Shafts::OffAxis, Cog::None),
        _ => return None,
    };
    axis_prop(state).map(|axis| Rotation { axis, shafts, cog })
}

/// `IRotate` of the ported kinetic blocks whose shafts follow their
/// `facing` or another property of the state.
#[expect(clippy::too_many_lines)]
fn rotation_of_state(block: &Block, state: BlockStateId) -> Option<Rotation> {
    let plain = |axis: Axis, shafts: Shafts| Rotation {
        axis,
        shafts,
        cog: Cog::None,
    };
    let facing = facing(state);
    // The valve handles turn as the hand crank does.
    let name = match block.name {
        n if n.ends_with("_valve_handle") => "create:hand_crank",
        n => n,
    };
    Some(match name {
        "create:creative_motor" => plain(facing?.to_axis(), Shafts::Towards),
        // `WaterWheelBlock`, `MechanicalPressBlock` and `GantryShaftBlock`:
        // shafts on both faces of the way they face.
        "create:water_wheel" | "create:mechanical_press" | "create:gantry_shaft" => {
            plain(facing?.to_axis(), Shafts::AlongAxis)
        }
        // The drill, the hand crank and the valve handles, and `BearingBlock`:
        // a shaft on the face they look away from.
        "create:mechanical_drill"
        | "create:encased_fan"
        | "create:cuckoo_clock"
        | "create:mysterious_cuckoo_clock"
        | "create:hand_crank"
        | "create:mechanical_bearing"
        | "create:windmill_bearing"
        | "create:clockwork_bearing"
        | "aeronautics:propeller_bearing"
        | "aeronautics:gyroscopic_propeller_bearing" => plain(facing?.to_axis(), Shafts::Behind),
        "create:mechanical_saw" => return saw_rotation(state),
        // `ElevatorPulleyBlock` and `EjectorBlock`: turn about the axis across
        // their horizontal facing, with shafts both ways.
        "create:elevator_pulley" | "create:weighted_ejector" => plain(
            facing?.clockwise_around(Axis::Y).to_axis(),
            Shafts::AlongAxis,
        ),
        // `HosePulleyBlock`: shaft only on the clockwise face; pipe on the opposite side.
        "create:hose_pulley" => plain(
            facing?.clockwise_around(Axis::Y).to_axis(),
            Shafts::Clockwise,
        ),
        // `BacktankBlock`: about Y, turned from above.
        "create:copper_backtank" | "create:netherite_backtank" => plain(Axis::Y, Shafts::Up),
        // `BasePropellerBlock`: turned about the way it faces, from behind it.
        "aeronautics:wooden_propeller"
        | "aeronautics:andesite_propeller"
        | "offroad:wheel_mount" => plain(facing?.to_axis(), Shafts::Behind),
        // `SmartPropellerBlock`: about Y, turned from the floor, or the
        // ceiling it hangs from.
        "aeronautics:smart_propeller" => plain(
            Axis::Y,
            if state_prop(state, "ceiling") == Some("true") {
                Shafts::Up
            } else {
                Shafts::Down
            },
        ),
        "create:belt" => plain(super::belt::axis(state), Shafts::Belt),
        // Simulated's `PortableEngineBlock`, a `HorizontalKineticBlock`: a
        // shaft on the face it looks at.
        name if crate::mods::simulated::portable_engine::is_engine(name) => {
            plain(facing?.to_axis(), Shafts::Towards)
        }
        // `TurntableBlock`: about Y, turned from below.
        "create:turntable" => plain(Axis::Y, Shafts::Down),
        // Simulated's `SteeringWheelBlock`: about Y, a shaft below it on the
        // floor and above it on the ceiling.
        "simulated:steering_wheel" => plain(
            Axis::Y,
            if state_prop(state, "on_floor") == Some("true") {
                Shafts::Down
            } else {
                Shafts::Up
            },
        ),
        // `ArmBlock`: about Y, driven through its small cogwheel base.
        "create:mechanical_arm" | "create:mechanical_mixer" => Rotation {
            axis: Axis::Y,
            shafts: Shafts::None,
            cog: Cog::Small,
        },
        // `MillstoneBlock`: about Y, shaft below and small cogwheel around it.
        "create:millstone" => Rotation {
            axis: Axis::Y,
            shafts: Shafts::Down,
            cog: Cog::Small,
        },
        // `ChainConveyorBlock`: about Y, shafts up and down plus chain links.
        "create:chain_conveyor" => plain(Axis::Y, Shafts::AlongAxis),
        // `SequencedGearshiftBlock`: upright where it stands so, else about
        // the axis it was placed on.
        "create:sequenced_gearshift" => plain(
            if state_prop(state, "vertical") == Some("true") {
                Axis::Y
            } else {
                axis_prop(state)?
            },
            Shafts::AlongAxis,
        ),
        // `MechanicalCrafterBlock`, `PumpBlock` and `FlapDisplayBlock`: driven
        // through their small cogwheel along facing (no shaft on the facing ends).
        "create:mechanical_crafter" | "create:mechanical_pump" | "create:display_board" => {
            Rotation {
                axis: facing?.to_axis(),
                shafts: Shafts::None,
                cog: Cog::Small,
            }
        }
        // `GaugeBlock`, `DeployerBlock`, `MechanicalPistonBlock`,
        // `GantryCarriageBlock` and `FluidValveBlock`, Simulated's
        // `RopeWinchBlock` and Offroad's `BoreheadBearingBlock`:
        // `DirectionalAxisKineticBlock`, about the axis across the way they face.
        "create:speedometer"
        | "create:stressometer"
        | "create:deployer"
        | "create:mechanical_piston"
        | "create:sticky_mechanical_piston"
        | "create:gantry_carriage"
        | "create:fluid_valve"
        | "simulated:directional_gearshift"
        | "simulated:rope_winch"
        | "aeronautics:mounted_potato_cannon"
        | "offroad:borehead_bearing" => {
            plain(axis_across(facing?, along_first(state)), Shafts::AlongAxis)
        }
        // Simulated's `TorsionSpringBlock`: turned from behind, about the way
        // it faces; its output shaft is the second cell, `TorsionOutput`.
        "simulated:torsion_spring" => plain(facing?.to_axis(), Shafts::Behind),
        // Simulated's `SwivelBearingBlock`: along the way it faces, from the
        // back only once it has assembled its plate, which turns ahead of it.
        "simulated:swivel_bearing" => plain(
            facing?.to_axis(),
            if mods::state_prop(state, "assembled") == Some("true") {
                Shafts::Behind
            } else {
                Shafts::AlongAxis
            },
        ),
        // Its plate, `SwivelBearingPlateBlock`: a shaft into what it holds.
        "simulated:swivel_bearing_link_block" => plain(facing?.to_axis(), Shafts::Towards),
        _ => return None,
    })
}

/// `DirectionalAxisKineticBlock.getRotationAxis`: of the two axes across
/// `facing`, the first (X, or Y for a vertical facing) where the state is
/// `axis_along_first`, else the second.
#[must_use]
pub(crate) const fn axis_across(facing: BlockDirection, along_first: bool) -> Axis {
    match facing.to_axis() {
        Axis::X => {
            if along_first {
                Axis::Y
            } else {
                Axis::Z
            }
        }
        Axis::Y => {
            if along_first {
                Axis::X
            } else {
                Axis::Z
            }
        }
        Axis::Z => {
            if along_first {
                Axis::X
            } else {
                Axis::Y
            }
        }
    }
}

/// The `axis_along_first` of a state.
fn along_first(state: BlockStateId) -> bool {
    pumpkin_data::mods::state_prop(state, "axis_along_first") == Some("true")
}

/// Whether `block` is one of the two the dump lists with an `axis` that is
/// really Create's `HORIZONTAL_AXIS`.
#[must_use]
pub(crate) fn has_horizontal_axis(block: &Block) -> bool {
    matches!(
        block.name,
        "create:rotation_speed_controller" | "create:sequenced_gearshift" | "create:rope_pulley"
    )
}

/// `SawBlock`: a saw on a wall is turned from behind, about the way it
/// faces; an upright one along its axis, which `axis_along_first` picks
/// (`DirectionalAxisKineticBlock.getRotationAxis`).
fn saw_rotation(state: BlockStateId) -> Option<Rotation> {
    let facing = facing(state)?;
    if facing.is_horizontal() {
        return Some(Rotation {
            axis: facing.to_axis(),
            shafts: Shafts::Behind,
            cog: Cog::None,
        });
    }
    let along_first = pumpkin_data::mods::state_prop(state, "axis_along_first") == Some("true");
    Some(Rotation {
        axis: if along_first { Axis::X } else { Axis::Z },
        shafts: Shafts::AlongAxis,
        cog: Cog::None,
    })
}

/// The `axis` property of a state.
pub(in crate::mods) fn axis_prop(state: BlockStateId) -> Option<Axis> {
    match pumpkin_data::mods::state_prop(state, "axis") {
        Some("x") => Some(Axis::X),
        Some("y") => Some(Axis::Y),
        Some("z") => Some(Axis::Z),
        _ => None,
    }
}

/// `KineticBlock.areStatesKineticallyEquivalent`: the same block, turning
/// about the same axis.
#[must_use]
pub fn kinetically_equivalent(from: BlockStateId, to: BlockStateId) -> bool {
    let (from_block, to_block) = (Block::from_state_id(from), Block::from_state_id(to));
    // `SequencedGearshiftBlock`: never, as its speed changes with its step.
    if from_block.name == "create:sequenced_gearshift"
        || to_block.name == "create:sequenced_gearshift"
    {
        return false;
    }
    from_block == to_block
        && rotation(from_block, from).map(|it| it.axis) == rotation(to_block, to).map(|it| it.axis)
        // `BeltBlock.areStatesKineticallyEquivalent`: the part stays too.
        && (from_block.name != "create:belt"
            || pumpkin_data::mods::state_prop(from, "part")
                == pumpkin_data::mods::state_prop(to, "part"))
        // `EncasedCogwheelBlock`: which ends carry a shaft stays too.
        && (rotation(from_block, from).map(|it| it.shafts) != Some(Shafts::EncasedCog)
            || (state_prop(from, "top_shaft") == state_prop(to, "top_shaft")
                && state_prop(from, "bottom_shaft") == state_prop(to, "bottom_shaft")))
        // `ChainGearshiftBlock` and `GantryShaftBlock`: and whether powered.
        && (!matches!(
            from_block.name,
            "create:adjustable_chain_gearshift" | "create:gantry_shaft"
        ) || state_prop(from, "powered") == state_prop(to, "powered"))
}

/// The `axis`, `part` and `axis_along_first` of a chain drive's state.
pub(crate) fn chain_part(state: BlockStateId) -> ChainPart {
    match state_prop(state, "part") {
        Some("start") => ChainPart::Start,
        Some("middle") => ChainPart::Middle,
        Some("end") => ChainPart::End,
        _ => ChainPart::None,
    }
}

/// `ChainDriveBlock.Part`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChainPart {
    Start,
    Middle,
    End,
    None,
}

/// `ChainDriveBlock.getConnectionAxis`: the way a line of chain drives runs
/// through the block: the first axis across its own where it is
/// `axis_along_first`, else the second.
#[must_use]
pub(crate) fn chain_connection_axis(axis: Axis, along_first: bool) -> Axis {
    if along_first {
        if axis == Axis::X { Axis::Y } else { Axis::X }
    } else if axis == Axis::Z {
        Axis::Y
    } else {
        Axis::Z
    }
}

fn chain_state_connection_axis(state: BlockStateId) -> Option<Axis> {
    Some(chain_connection_axis(axis_prop(state)?, along_first(state)))
}

/// `ChainDriveBlock.areBlocksConnected`: the chain of `from` reaches on to
/// `other`, `direction` away.
#[must_use]
pub(crate) fn chain_drives_connected(
    from: BlockStateId,
    other: BlockStateId,
    direction: BlockDirection,
) -> bool {
    let (Some(from_axis), Some(other_axis)) = (
        chain_state_connection_axis(from),
        chain_state_connection_axis(other),
    ) else {
        return false;
    };
    if other_axis != from_axis || direction.to_axis() != from_axis {
        return false;
    }
    let part = chain_part(from);
    if along(from_axis, direction.to_offset()) > 0 {
        matches!(part, ChainPart::Start | ChainPart::Middle)
    } else {
        matches!(part, ChainPart::End | ChainPart::Middle)
    }
}

/// `ChainDriveBlock.getRotationSpeedModifier`: what the one end's adjustable
/// chain gearshift turns at, over the other's.
fn chain_speed_modifier(from: &Arc<dyn BlockEntity>, to: &Arc<dyn BlockEntity>) -> f32 {
    let modifier = |entity: &Arc<dyn BlockEntity>| {
        entity
            .as_any()
            .downcast_ref::<super::blocks::KineticBlockEntity>()
            .map_or(1.0, super::blocks::KineticBlockEntity::chain_modifier)
    };
    modifier(from) / modifier(to)
}

/// `RotationPropagator.isLargeCogToSpeedController`: a large cogwheel lying
/// on the controller right below it, across its shaft.
#[must_use]
pub(crate) fn large_cog_to_speed_controller(
    cog: (&Block, BlockStateId),
    controller: (&Block, BlockStateId),
    diff: Vector3<i32>,
) -> bool {
    if diff != Vector3::new(0, -1, 0) || controller.0.name != "create:rotation_speed_controller" {
        return false;
    }
    let Some(cog) = rotation(cog.0, cog.1) else {
        return false;
    };
    let Some(controller) = rotation(controller.0, controller.1) else {
        return false;
    };
    cog.cog == Cog::Large && cog.axis != Axis::Y && controller.axis != cog.axis
}

/// `Direction.getNearest`: the direction whose way lies most along `offset`.
#[must_use]
pub fn nearest(offset: Vector3<i32>) -> BlockDirection {
    let mut best = BlockDirection::Down;
    let mut best_dot = i32::MIN;
    for direction in BlockDirection::all() {
        let normal = direction.to_offset();
        let dot = offset.x * normal.x + offset.y * normal.y + offset.z * normal.z;
        if dot > best_dot {
            best_dot = dot;
            best = direction;
        }
    }
    best
}

const fn along(axis: Axis, offset: Vector3<i32>) -> i32 {
    match axis {
        Axis::X => offset.x,
        Axis::Y => offset.y,
        Axis::Z => offset.z,
    }
}

/// `RotationPropagator.getRotationSpeedModifier`: the factor the block at
/// `from` turns the one at `to` at; 0 when they do not connect.
#[expect(clippy::too_many_lines)]
pub fn speed_modifier(
    world: &Arc<World>,
    from: &Arc<dyn BlockEntity>,
    to: &Arc<dyn BlockEntity>,
) -> f32 {
    let from_position = kinetics::plain_position(&from.get_position());
    let to_position = kinetics::plain_position(&to.get_position());
    let (from_block, from_state) = world.get_block_and_state(&from_position);
    let (to_block, to_state) = world.get_block_and_state(&to_position);
    let Some(from_rotation) = cell_rotation(from, (from_block, from_state.id)) else {
        return 0.0;
    };
    let Some(to_rotation) = cell_rotation(to, (to_block, to_state.id)) else {
        return 0.0;
    };
    let diff = to_position.0.sub(&from_position.0);
    let direction = nearest(diff);
    let aligned = [Axis::X, Axis::Y, Axis::Z]
        .into_iter()
        .filter(|axis| *axis != direction.to_axis())
        .all(|axis| along(axis, diff) == 0);
    let by_axis = aligned
        && from_rotation.has_shaft_towards(from_state.id, direction)
        && to_rotation.has_shaft_towards(to_state.id, direction.opposite());
    let by_gears = from_rotation.cog == Cog::Small && to_rotation.cog == Cog::Small;
    // Cells linked by what the block says turn each other whatever lies
    // between them, as a swivel bearing and its plate do.
    if let Some(link) = kinetics::of(from).and_then(|kinetic| kinetic.link_modifier(to)) {
        return link;
    }
    // The two cells of an `ExtraKinetics` block turn each other by what the
    // block says, with no shafts between them.
    if from_position == to_position
        && let Some(custom) =
            kinetics::of(from).and_then(|kinetic| kinetic.propagate_to_extra(world, from, to))
        && custom != 0.0
    {
        return custom;
    }
    // `ChainConveyorBlockEntity.propagateRotationTo`: linked chain conveyors
    // turn together at 1:1 across their chain connections.
    if let (Some(from_cc), Some(to_cc)) = (
        from.as_any()
            .downcast_ref::<super::chain_conveyor::ChainConveyorBlockEntity>(),
        to.as_any()
            .downcast_ref::<super::chain_conveyor::ChainConveyorBlockEntity>(),
    ) && from_cc.is_connected_to(to_position)
        && to_cc.is_connected_to(from_position)
    {
        return 1.0;
    }
    // `BeltBlockEntity.propagateRotationTo`: the segments of one belt turn
    // each other without shafts between them.
    if from_rotation.shafts == Shafts::Belt && to_rotation.shafts == Shafts::Belt && !by_axis {
        return if super::belt::same_controller(from, to) {
            1.0
        } else {
            0.0
        };
    }
    // `GantryShaftBlockEntity` <-> `GantryCarriageBlockEntity`: rotation
    // transfers bidirectionally across the pinion when the gantry shaft is powered.
    if let Some(gantry_mod) =
        gantry_speed_modifier((from_block, from_state.id), (to_block, to_state.id), diff)
    {
        return gantry_mod;
    }
    if by_axis {
        let to_modifier = axis_modifier(world, to, direction.opposite());
        let to_modifier = if to_modifier == 0.0 {
            0.0
        } else {
            1.0 / to_modifier
        };
        return axis_modifier(world, from, direction) * to_modifier;
    }
    // Attached chain drives: a line of them links where their shafts don't.
    if is_chain_drive(from_block) && is_chain_drive(to_block) {
        return if chain_drives_connected(from_state.id, to_state.id, direction) {
            chain_speed_modifier(from, to)
        } else {
            0.0
        };
    }
    if large_to_large(from_rotation, to_rotation, diff) {
        let from_along = along(from_rotation.axis, diff);
        let to_along = along(to_rotation.axis, diff);
        return if (from_along > 0) == (to_along > 0) {
            1.0
        } else {
            -1.0
        };
    }
    if from_rotation.cog == Cog::Large
        && to_rotation.cog == Cog::Small
        && large_to_small(from_rotation, to_rotation, diff)
    {
        return -2.0;
    }
    if to_rotation.cog == Cog::Large
        && from_rotation.cog == Cog::Small
        && large_to_small(to_rotation, from_rotation, diff)
    {
        return -0.5;
    }
    if by_gears {
        if diff.x.abs() + diff.y.abs() + diff.z.abs() != 1 {
            return 0.0;
        }
        if direction.to_axis() == from_rotation.axis {
            return 0.0;
        }
        if from_rotation.axis == to_rotation.axis {
            return -1.0;
        }
    }
    0.0
}

/// `GantryShaftBlockEntity` <-> `GantryCarriageBlockEntity` custom connection:
/// returns `Some(modifier)` when `from` and `to` are an attached shaft/carriage
/// pair (0.0 when the shaft is unpowered, ±1.0 when powered).
fn gantry_speed_modifier(
    from: (&Block, BlockStateId),
    to: (&Block, BlockStateId),
    diff: Vector3<i32>,
) -> Option<f32> {
    if diff.x.abs() + diff.y.abs() + diff.z.abs() != 1 {
        return None;
    }
    let dir = nearest(diff);
    let (shaft_state, carriage_state, carriage_dir) =
        if from.0.name == "create:gantry_shaft" && to.0.name == "create:gantry_carriage" {
            (from.1, to.1, dir)
        } else if from.0.name == "create:gantry_carriage" && to.0.name == "create:gantry_shaft" {
            (to.1, from.1, dir.opposite())
        } else {
            return None;
        };
    if facing(carriage_state) != Some(carriage_dir) {
        return None;
    }
    let shaft_facing = facing(shaft_state)?;
    if shaft_facing.to_axis() == carriage_dir.to_axis() {
        return None;
    }
    if state_prop(shaft_state, "powered") != Some("true") {
        return Some(0.0);
    }
    Some(
        crate::mods::create::contraption::gantry::gantry_pinion_modifier(
            shaft_facing,
            carriage_dir,
        ),
    )
}

/// `isLargeToLargeGear`: two large cogs on different axes, each one off
/// along the other's axis and level with it on their own.
fn large_to_large(from: Rotation, to: Rotation, diff: Vector3<i32>) -> bool {
    if from.cog != Cog::Large || to.cog != Cog::Large || from.axis == to.axis {
        return false;
    }
    [Axis::X, Axis::Y, Axis::Z].into_iter().all(|axis| {
        let component = along(axis, diff);
        if axis != from.axis && axis != to.axis {
            component == 0
        } else {
            component != 0
        }
    })
}

/// `isLargeToSmallCog`: a large cog on the small one's axis, level with it
/// there, and diagonal to it in the plane it turns in.
fn large_to_small(large: Rotation, small: Rotation, diff: Vector3<i32>) -> bool {
    large.axis == small.axis
        && along(large.axis, diff) == 0
        && [Axis::X, Axis::Y, Axis::Z]
            .into_iter()
            .filter(|axis| *axis != large.axis)
            .all(|axis| along(axis, diff).abs() == 1)
}

/// `RotationPropagator.getAxisModifier`: a relay with halves turns its
/// shafts at different speeds, and so does a driven borehead bearing
/// (Offroad's `RotationPropagatorMixin`).
fn axis_modifier(world: &Arc<World>, entity: &Arc<dyn BlockEntity>, face: BlockDirection) -> f32 {
    let Some(kinetic) = kinetics::of(entity) else {
        return 1.0;
    };
    let data = kinetics::data(entity);
    let driven = data.source.is_some() || is_source(entity, world);
    let borehead = entity
        .as_any()
        .downcast_ref::<crate::mods::offroad::borehead::BoreheadBearingBlockEntity>()
        .is_some();
    if driven && (kinetic.halves() || borehead) {
        kinetic.shaft_modifier(world, entity, face)
    } else {
        1.0
    }
}

/// `getConveyedSpeed`.
fn conveyed_speed(
    world: &Arc<World>,
    from: &Arc<dyn BlockEntity>,
    to: &Arc<dyn BlockEntity>,
) -> f32 {
    let (from_block, from_state) =
        world.get_block_and_state(&kinetics::plain_position(&from.get_position()));
    let (to_block, to_state) =
        world.get_block_and_state(&kinetics::plain_position(&to.get_position()));
    let diff = kinetics::plain_position(&to.get_position())
        .0
        .sub(&kinetics::plain_position(&from.get_position()).0);
    // Rotation Speed Controller <-> Large Gear
    if large_cog_to_speed_controller((from_block, from_state.id), (to_block, to_state.id), diff) {
        return super::relays::controller_conveyed_speed(from, to, true);
    }
    if large_cog_to_speed_controller(
        (to_block, to_state.id),
        (from_block, from_state.id),
        Vector3::new(-diff.x, -diff.y, -diff.z),
    ) {
        return super::relays::controller_conveyed_speed(to, from, false);
    }
    kinetics::theoretical_speed(from).unwrap_or(0.0) * speed_modifier(world, from, to)
}

/// `isConnected`.
pub fn connected(
    world: &Arc<World>,
    from: &Arc<dyn BlockEntity>,
    to: &Arc<dyn BlockEntity>,
) -> bool {
    let (from_block, from_state) =
        world.get_block_and_state(&kinetics::plain_position(&from.get_position()));
    let (to_block, to_state) =
        world.get_block_and_state(&kinetics::plain_position(&to.get_position()));
    large_cog_to_speed_controller(
        (from_block, from_state.id),
        (to_block, to_state.id),
        kinetics::plain_position(&to.get_position())
            .0
            .sub(&kinetics::plain_position(&from.get_position()).0),
    ) || speed_modifier(world, from, to) != 0.0
}

/// `ChainDriveBlock` and its adjustable gearshift.
#[must_use]
pub(crate) fn is_chain_drive(block: &Block) -> bool {
    matches!(
        block.name,
        "create:encased_chain_drive" | "create:adjustable_chain_gearshift"
    )
}

/// `getPotentialNeighbourLocations`: the six sides, and for a cogwheel the
/// diagonals its teeth reach.
pub fn potential_neighbours(world: &Arc<World>, position: &BlockPos) -> Vec<BlockPos> {
    let position = &kinetics::plain_position(position);
    let mut neighbours = Vec::new();
    for direction in BlockDirection::all() {
        let relative = position.offset(direction.to_offset());
        if world.level.is_chunk_loaded(&relative.chunk_position()) {
            neighbours.push(relative);
            // An `ExtraKinetics` block beside it is reached through its
            // second cell as well.
            if let Some(neighbour) = world.get_block_entity(&relative)
                && kinetics::of(&neighbour)
                    .is_some_and(|kinetic| kinetic.extra_kinetics().is_some())
            {
                neighbours.push(kinetics::extra_position(&relative));
            }
        }
    }
    let (block, state) = world.get_block_and_state(position);
    let Some(rotation) = rotation(block, state.id) else {
        return neighbours;
    };
    // `addPropagationLocations`: a small cog's diagonals in the plane it
    // turns in, a large one's all of them. `canPropagateDiagonally`: a belt
    // on a slope meets its next segment diagonally.
    let sloped_belt = block.name == "create:belt"
        && matches!(
            pumpkin_data::mods::state_prop(state.id, "slope"),
            Some("upward" | "downward")
        );
    if sloped_belt {
        for diagonal in diagonals(
            position,
            Rotation {
                axis: rotation.axis,
                shafts: Shafts::None,
                cog: Cog::Small,
            },
        ) {
            neighbours.push(diagonal);
        }
    } else if rotation.cog != Cog::None {
        neighbours.extend(diagonals(position, rotation));
    }
    if block.name == super::chain_conveyor::CHAIN_CONVEYOR
        && let Some(conveyor) = super::chain_conveyor::conveyor_at(world, position)
    {
        for target in conveyor.connected_positions() {
            if world.level.is_chunk_loaded(&target.chunk_position()) {
                neighbours.push(target);
            }
        }
    }
    neighbours
}

/// `addPropagationLocations`: the diagonals a cog's teeth reach, in the
/// plane it turns in for a small one, all of them for a large one.
fn diagonals(position: &BlockPos, rotation: Rotation) -> Vec<BlockPos> {
    let every = rotation.cog == Cog::Large;
    let mut diagonals = Vec::new();
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                let offset = Vector3::new(x, y, z);
                let in_plane = along(rotation.axis, offset) == 0;
                if x * x + y * y + z * z == 2 && (in_plane || every) {
                    diagonals.push(position.offset(offset));
                }
            }
        }
    }
    diagonals
}

/// `IRotate` of a kinetic cell: its own when it is an `ExtraKinetics`
/// block's second cell, else its block's.
fn cell_rotation(entity: &Arc<dyn BlockEntity>, block: (&Block, BlockStateId)) -> Option<Rotation> {
    kinetics::of(entity)
        .and_then(|kinetic| kinetic.cell_rotation(block.1))
        .or_else(|| rotation(block.0, block.1))
}

/// `getPotentialNeighbourLocations` of a kinetic cell: its block's, and for
/// the second cell of an `ExtraKinetics` block the diagonals its own cog
/// reaches, and the block's other cell when the two turn each other.
pub(super) fn neighbour_positions(
    world: &Arc<World>,
    entity: &Arc<dyn BlockEntity>,
) -> Vec<BlockPos> {
    let own = entity.get_position();
    let mut positions = potential_neighbours(world, &own);
    if let Some(kinetic) = kinetics::of(entity) {
        positions.extend(kinetic.linked_cells());
    }
    let (block, state) = world.get_block_and_state(&kinetics::plain_position(&own));
    if let Some(cell) = cell_rotation(entity, (block, state.id))
        && cell.cog != Cog::None
        && rotation(block, state.id).is_none_or(|block_rotation| block_rotation.cog == Cog::None)
    {
        for diagonal in diagonals(&kinetics::plain_position(&own), cell) {
            if !positions.contains(&diagonal) {
                positions.push(diagonal);
            }
        }
    }
    if let Some(kinetic) = kinetics::of(entity)
        && kinetic.connects_extra()
    {
        if kinetics::is_extra(&own) {
            positions.push(kinetics::plain_position(&own));
        } else if let Some(extra) = kinetic.extra_kinetics() {
            positions.push(extra.get_position());
        }
    }
    positions
}

/// `getConnectedNeighbours`.
fn connected_neighbours(
    world: &Arc<World>,
    entity: &Arc<dyn BlockEntity>,
) -> Vec<(BlockPos, Arc<dyn BlockEntity>)> {
    neighbour_positions(world, entity)
        .into_iter()
        .filter_map(|position| {
            let neighbour = kinetics::at(world, &position)?;
            let joined =
                connected(world, entity, &neighbour) || connected(world, &neighbour, entity);
            joined.then_some((position, neighbour))
        })
        .collect()
}

/// What one neighbour of `propagateNewSource`'s loop comes to.
enum Step {
    /// The block broke: its own loop ends.
    Broke,
    /// The neighbour turns now, and spreads its speed in its turn.
    Through(BlockPos),
    Nothing,
}

/// `handleAdded` -> `propagateNewSource`: the block at `position` has
/// joined, or been switched, or been asked to look again.
///
/// The speeds it and its neighbours agree on are settled, and what cannot
/// be settled breaks the block. The recursion Create makes is a walk here,
/// in the same order, so that a long line of shafts does not use the stack.
pub fn propagate_new_source(world: &Arc<World>, position: &BlockPos) {
    enum Visit {
        Block(BlockPos),
        Rest {
            from: BlockPos,
            rest: Vec<(BlockPos, Arc<dyn BlockEntity>)>,
            next: usize,
        },
    }
    let mut stack = vec![Visit::Block(*position)];
    while let Some(visit) = stack.pop() {
        // Whether this block's other neighbours wait on the stack, to be
        // dropped when the block breaks.
        let (from_position, neighbour, waiting) = match visit {
            Visit::Block(position) => {
                let Some(entity) = kinetics::at(world, &position) else {
                    continue;
                };
                let mut neighbours = connected_neighbours(world, &entity);
                if neighbours.is_empty() {
                    continue;
                }
                let first = neighbours.remove(0);
                let waiting = !neighbours.is_empty();
                if waiting {
                    stack.push(Visit::Rest {
                        from: position,
                        rest: neighbours,
                        next: 0,
                    });
                }
                (position, first, waiting)
            }
            Visit::Rest { from, rest, next } => {
                let neighbour = rest[next].clone();
                let waiting = next + 1 < rest.len();
                if waiting {
                    stack.push(Visit::Rest {
                        from,
                        rest,
                        next: next + 1,
                    });
                }
                (from, neighbour, waiting)
            }
        };
        let Some(entity) = kinetics::at(world, &from_position) else {
            continue;
        };
        match settle(world, &from_position, &entity, &neighbour) {
            Step::Broke => {
                if waiting {
                    stack.pop();
                }
            }
            Step::Through(position) => stack.push(Visit::Block(position)),
            Step::Nothing => {}
        }
    }
}

/// One neighbour of `propagateNewSource`'s loop, for the block `from` at
/// `from_position`.
fn settle(
    world: &Arc<World>,
    from_position: &BlockPos,
    from: &Arc<dyn BlockEntity>,
    neighbour: &(BlockPos, Arc<dyn BlockEntity>),
) -> Step {
    let (to_position, to) = neighbour;
    let from_data = kinetics::data(from);
    let to_data = kinetics::data(to);
    let new_speed = conveyed_speed(world, from, to);
    let opposite_speed = conveyed_speed(world, to, from);
    if new_speed == 0.0 && opposite_speed == 0.0 {
        return Step::Nothing;
    }
    let incompatible =
        new_speed.signum() != to_data.speed.signum() && new_speed != 0.0 && to_data.speed != 0.0;
    let too_fast =
        new_speed.abs() > MAX_ROTATION_SPEED || opposite_speed.abs() > MAX_ROTATION_SPEED;
    let flickered = from_data.flicker_tally > MAX_FLICKER_SCORE;
    if too_fast || flickered || incompatible {
        world.break_block(from_position, None, BlockFlags::NOTIFY_ALL);
        return Step::Broke;
    }
    if opposite_speed.abs() > from_data.speed.abs() {
        let previous = kinetics::speed(from).unwrap_or(0.0);
        kinetics::set_source(world, from, to_position);
        kinetics::set_speed(from, opposite_speed);
        kinetics::on_speed_changed(world, from, previous);
        kinetics::sync(world, from);
        return Step::Through(*from_position);
    }
    if new_speed.abs() < to_data.speed.abs() {
        if (to_data.speed - new_speed).abs() <= 1.0e-4 {
            return Step::Nothing;
        }
        let previous = kinetics::speed(to).unwrap_or(0.0);
        kinetics::set_speed(to, new_speed);
        kinetics::set_source(world, to, from_position);
        kinetics::on_speed_changed(world, to, previous);
        kinetics::sync(world, to);
        return Step::Through(*to_position);
    }
    if from_data.network.is_some() && from_data.network != to_data.network {
        if from_data.source == Some(*to_position) {
            kinetics::remove_source(world, from);
        }
        let previous = kinetics::speed(to).unwrap_or(0.0);
        kinetics::set_source(world, to, from_position);
        kinetics::set_speed(to, conveyed_speed(world, from, to));
        kinetics::on_speed_changed(world, to, previous);
        kinetics::sync(world, to);
        return Step::Through(*to_position);
    }
    let epsilon = to_data.speed.abs() / 256.0 / 256.0;
    if new_speed.abs() > to_data.speed.abs() + epsilon {
        world.break_block(from_position, None, BlockFlags::NOTIFY_ALL);
        return Step::Broke;
    }
    Step::Nothing
}

/// `propagateMissingSource`: the block at `position` lost what turned it.
///
/// The blocks that took their speed from it lose theirs in their turn,
/// until one is found that still turns or makes its own speed, which then
/// spreads it again.
pub fn propagate_missing_source(world: &Arc<World>, position: &BlockPos) {
    let mut frontier = VecDeque::from([*position]);
    let missing = kinetics::data_at(world, position).and_then(|data| data.source);
    let mut potential = Vec::new();
    while let Some(at) = frontier.pop_front() {
        let Some(entity) = kinetics::at(world, &at) else {
            continue;
        };
        kinetics::remove_source(world, &entity);
        kinetics::sync(world, &entity);
        for (neighbour_position, neighbour) in connected_neighbours(world, &entity) {
            let data = kinetics::data(&neighbour);
            if Some(neighbour_position) == missing || data.source.is_none() {
                continue;
            }
            if data.source != Some(at) || is_source(&neighbour, world) {
                potential.push(neighbour_position);
            }
            if data.source == Some(at) {
                frontier.push_back(neighbour_position);
            }
        }
    }
    for candidate in potential {
        if let Some(entity) = kinetics::at(world, &candidate)
            && (kinetics::data(&entity).source.is_some() || is_source(&entity, world))
        {
            propagate_new_source(world, &candidate);
            return;
        }
    }
}
