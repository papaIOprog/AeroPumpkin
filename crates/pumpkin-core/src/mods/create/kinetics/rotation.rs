//! The block side of the kinetics, `IRotate`, and `RotationPropagator`,
//! which spreads a generator's speed through the blocks that connect to it.

use std::collections::VecDeque;
use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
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
            Shafts::None => false,
        }
    }
}

/// `IRotate` of the ported kinetic blocks, by name; `None` for any other.
#[must_use]
pub fn rotation(block: &Block, state: BlockStateId) -> Option<Rotation> {
    let (shafts, cog) = match block.name {
        "create:shaft"
        | "create:andesite_encased_shaft"
        | "create:brass_encased_shaft"
        | "create:metal_girder_encased_shaft"
        | "create:clutch"
        | "create:gearshift"
        | "create:crushing_wheel" => (Shafts::AlongAxis, Cog::None),
        "create:cogwheel" => (Shafts::AlongAxis, Cog::Small),
        "create:large_cogwheel" => (Shafts::AlongAxis, Cog::Large),
        "create:gearbox" => (Shafts::OffAxis, Cog::None),
        "create:creative_motor" => {
            return facing(state).map(|facing| Rotation {
                axis: facing.to_axis(),
                shafts: Shafts::Towards,
                cog: Cog::None,
            });
        }
        "create:mechanical_drill" => {
            return facing(state).map(|facing| Rotation {
                axis: facing.to_axis(),
                shafts: Shafts::Behind,
                cog: Cog::None,
            });
        }
        "create:mechanical_saw" => return saw_rotation(state),
        // `BearingBlock`: its shaft is on the face it looks away from.
        "create:mechanical_bearing"
        | "create:windmill_bearing"
        | "create:clockwork_bearing"
        | "aeronautics:propeller_bearing"
        | "aeronautics:gyroscopic_propeller_bearing" => {
            return facing(state).map(|facing| Rotation {
                axis: facing.to_axis(),
                shafts: Shafts::Behind,
                cog: Cog::None,
            });
        }
        // `ElevatorPulleyBlock`: it turns about the axis across its facing,
        // with shafts both ways.
        "create:elevator_pulley" => {
            return facing(state).map(|facing| Rotation {
                axis: facing.clockwise_around(Axis::Y).to_axis(),
                shafts: Shafts::AlongAxis,
                cog: Cog::None,
            });
        }
        // `BasePropellerBlock`: turned about the way it faces, from behind it.
        "aeronautics:wooden_propeller" | "aeronautics:andesite_propeller" => {
            return facing(state).map(|facing| Rotation {
                axis: facing.to_axis(),
                shafts: Shafts::Behind,
                cog: Cog::None,
            });
        }
        // `SmartPropellerBlock`: about Y, turned from the floor, or the
        // ceiling it hangs from.
        "aeronautics:smart_propeller" => {
            return Some(Rotation {
                axis: Axis::Y,
                shafts: if pumpkin_data::mods::state_prop(state, "ceiling") == Some("true") {
                    Shafts::Up
                } else {
                    Shafts::Down
                },
                cog: Cog::None,
            });
        }
        "create:belt" => {
            return Some(Rotation {
                axis: super::belt::axis(state),
                shafts: Shafts::Belt,
                cog: Cog::None,
            });
        }
        // `TurntableBlock`: about Y, turned from below.
        "create:turntable" => {
            return Some(Rotation {
                axis: Axis::Y,
                shafts: Shafts::Down,
                cog: Cog::None,
            });
        }
        // `ArmBlock`: about Y, driven through its small cogwheel base.
        "create:mechanical_arm" => {
            return Some(Rotation {
                axis: Axis::Y,
                shafts: Shafts::None,
                cog: Cog::Small,
            });
        }
        // `ChainConveyorBlock`: about Y, shafts up and down plus chain links.
        "create:chain_conveyor" => {
            return Some(Rotation {
                axis: Axis::Y,
                shafts: Shafts::AlongAxis,
                cog: Cog::None,
            });
        }
        _ => return None,
    };
    axis_prop(state).map(|axis| Rotation { axis, shafts, cog })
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
fn axis_prop(state: BlockStateId) -> Option<Axis> {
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
    from_block == to_block
        && rotation(from_block, from).map(|it| it.axis) == rotation(to_block, to).map(|it| it.axis)
        // `BeltBlock.areStatesKineticallyEquivalent`: the part stays too.
        && (from_block.name != "create:belt"
            || pumpkin_data::mods::state_prop(from, "part")
                == pumpkin_data::mods::state_prop(to, "part"))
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
pub fn speed_modifier(
    world: &Arc<World>,
    from: &Arc<dyn BlockEntity>,
    to: &Arc<dyn BlockEntity>,
) -> f32 {
    let from_position = from.get_position();
    let to_position = to.get_position();
    let (from_block, from_state) = world.get_block_and_state(&from_position);
    let (to_block, to_state) = world.get_block_and_state(&to_position);
    let Some(from_rotation) = rotation(from_block, from_state.id) else {
        return 0.0;
    };
    let Some(to_rotation) = rotation(to_block, to_state.id) else {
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
    if by_axis {
        let to_modifier = axis_modifier(world, to, direction.opposite());
        let to_modifier = if to_modifier == 0.0 {
            0.0
        } else {
            1.0 / to_modifier
        };
        return axis_modifier(world, from, direction) * to_modifier;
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
/// shafts at different speeds.
fn axis_modifier(world: &Arc<World>, entity: &Arc<dyn BlockEntity>, face: BlockDirection) -> f32 {
    let Some(kinetic) = kinetics::of(entity) else {
        return 1.0;
    };
    let data = kinetics::data(entity);
    let driven = data.source.is_some() || is_source(entity, world);
    if driven && kinetic.halves() {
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
    kinetics::theoretical_speed(from).unwrap_or(0.0) * speed_modifier(world, from, to)
}

/// `isConnected`.
pub fn connected(
    world: &Arc<World>,
    from: &Arc<dyn BlockEntity>,
    to: &Arc<dyn BlockEntity>,
) -> bool {
    speed_modifier(world, from, to) != 0.0
}

/// `getPotentialNeighbourLocations`: the six sides, and for a cogwheel the
/// diagonals its teeth reach.
pub fn potential_neighbours(world: &Arc<World>, position: &BlockPos) -> Vec<BlockPos> {
    let mut neighbours = Vec::new();
    for direction in BlockDirection::all() {
        let relative = position.offset(direction.to_offset());
        if world.level.is_chunk_loaded(&relative.chunk_position()) {
            neighbours.push(relative);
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
    let every_diagonal = rotation.cog == Cog::Large;
    if rotation.cog != Cog::None || sloped_belt {
        for x in -1..=1 {
            for y in -1..=1 {
                for z in -1..=1 {
                    let offset = Vector3::new(x, y, z);
                    let in_plane = along(rotation.axis, offset) == 0;
                    if x * x + y * y + z * z == 2 && (in_plane || every_diagonal) {
                        neighbours.push(position.offset(offset));
                    }
                }
            }
        }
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

/// `getConnectedNeighbours`.
fn connected_neighbours(
    world: &Arc<World>,
    entity: &Arc<dyn BlockEntity>,
) -> Vec<(BlockPos, Arc<dyn BlockEntity>)> {
    potential_neighbours(world, &entity.get_position())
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
        world.update_block_entity(from);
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
        world.update_block_entity(to);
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
        world.update_block_entity(to);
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
        world.update_block_entity(&entity);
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
