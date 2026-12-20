//! The docking connectors at work, as Simulated runs them: each
//! connector's tick, the pairs the extended ones find, the lock a pair
//! reaches, and what the physics is fed every tick.
//!
//! Simulated keeps a `MagnetMap` of pairs each connector adds to as it
//! searches; here the pairs are made afresh every tick from what the
//! connectors remember, in one pass over all of them.

use std::sync::Arc;

use pumpkin_data::{Block, BlockDirection};
use pumpkin_sublevel::{Dock, DockPair, MagnetEnd};
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::sable::{conjugate, hamilton, slerp};
use super::{World, rotate};
use crate::block::entities::BlockEntity;
use crate::mods::create::decoration::{flag, set_flag};
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::mods::simulated::docking_connector::{
    self, ConnectorData, DockingConnectorBlockEntity, DockingState, PAIRED_BLOCK, Smoother,
};
use crate::mods::simulated::nav_table::FacingRotation;

/// `dockingConnectorAngleTolerance`, in radians, and
/// `dockingConnectorDistanceTolerance`: a pair this close to facing each
/// other, and this close together, docks.
const ANGLE_TOLERANCE: f64 = 20.0f64.to_radians();
const DISTANCE_TOLERANCE: f64 = 0.5;

/// What a tick of the connectors gives the physics.
#[derive(Default)]
pub(super) struct Docking {
    /// Every pair of extended connectors facing each other within reach.
    pub pairs: Vec<DockPair>,
    /// The lock's constraint of every locking or locked pair.
    pub docks: Vec<Dock>,
}

/// Where a connector stands.
struct Place {
    /// The sub-level it stands on; `None` in the world.
    sub_level: Option<u32>,
    /// How its craft is turned, `(x, y, z, w)`; upright in the world.
    orientation: [f32; 4],
    /// Its tip in the world.
    tip: Vector3<f64>,
    /// Its tip in its craft's own frame (the world's in the world).
    tip_local: Vector3<f64>,
    /// Its magnet position in the world, where the pair's force works.
    magnet: Vector3<f64>,
    /// The way it faces.
    points: BlockDirection,
}

impl World {
    /// A tick of every docking connector, as `DockingConnectorBlockEntity
    /// .tick`, `MagnetMap.tick` and `DockingConnectorPair.dock` run them.
    pub(super) fn docking_tick(self: &Arc<Self>) -> Docking {
        if !docking_connector::any_loaded() {
            return Docking::default();
        }
        let mut connectors: Vec<Arc<DockingConnectorBlockEntity>> = Vec::new();
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                if let Some(connector) = DockingConnectorBlockEntity::own(entity) {
                    connectors.push(connector);
                }
            }
        }
        for connector in &connectors {
            self.tick_connector(connector);
        }
        let mut found = Found::default();
        for index in 0..connectors.len() {
            self.search_pairs(&connectors, index, &mut found);
        }
        for (first, second) in found.pairs.iter().copied() {
            self.dock(&connectors[first], &connectors[second], false);
        }
        let pairs = found
            .pairs
            .iter()
            .filter(|(first, second)| {
                // `MagnetPair.physicsTick`: only connectors still free to
                // move act on each other.
                connectors[*first].magnet_active() && connectors[*second].magnet_active()
            })
            .filter_map(|(first, second)| {
                let first = self.dock_end(&connectors[*first])?;
                let second = self.dock_end(&connectors[*second])?;
                Some(DockPair {
                    first: first.0,
                    second: second.0,
                    closest: [first.1, second.1],
                    facing: [first.2, second.2],
                })
            })
            .collect();
        let docks = connectors
            .iter()
            .filter_map(|connector| self.dock_frame(connector))
            .collect();
        Docking { pairs, docks }
    }

    /// `DockingConnectorBlockEntity.tick`.
    fn tick_connector(self: &Arc<Self>, connector: &Arc<DockingConnectorBlockEntity>) {
        let position = connector.get_position();
        let state = self.get_block_state_id(&position);
        let Some(points) = facing(state) else {
            return;
        };
        let front = position.offset(points.to_offset());
        let (front_block, front_state) = self.get_block_and_state(&front);
        // Anything but its own plate in front stops the connector.
        let own_plate =
            front_block.name == PAIRED_BLOCK && facing(front_state.id) == Some(points.opposite());
        let powered = flag(state, "powered") && (front_state.is_air() || own_plate);
        connector.lock().powered = powered;
        if connector.is_extended() && front_block.name != PAIRED_BLOCK {
            let plate = Block::from_registry_key(PAIRED_BLOCK)
                .and_then(|block| {
                    with(
                        block,
                        block.default_state.id,
                        "facing",
                        direction_name(points.opposite()),
                    )
                })
                .unwrap_or(Block::AIR.default_state.id);
            self.set_block_state(&front, plate, BlockFlags::NOTIFY_ALL);
        }
        // A pair that no longer points back is lost.
        if let Some(other) = connector.other_position()
            && !self
                .get_block_entity(&other)
                .and_then(|entity| DockingConnectorBlockEntity::own(&entity))
                .is_some_and(|other| other.other_position() == Some(position))
        {
            connector.undock(self);
            connector.lock().state = DockingState::Extended;
            connector.sync(self);
        }
        let (retracting, was_fully) = {
            let mut data = connector.lock();
            let previous = data.extension.target;
            let powered = data.powered;
            data.extension.chase(if powered { 1.0 } else { 0.0 });
            (
                previous != data.extension.target && !powered,
                data.extension.value == 1.0,
            )
        };
        if retracting && front_block.name == PAIRED_BLOCK {
            self.set_block_state(&front, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
        }
        let fully;
        let unpowered_with_pair;
        {
            let mut data = connector.lock();
            data.extension.tick();
            fully = data.extension.value == 1.0;
            let holds = data.other.is_some() || data.virtual_lock;
            data.feet.chase(if holds { 1.0 } else { 0.0 });
            data.feet.tick();
            // `updateState`: unpowered, a connector with a pair lets go.
            unpowered_with_pair =
                !data.powered && data.state != DockingState::Unpowered && data.other.is_some();
            update_state(&mut data);
        };
        if was_fully != fully
            && let Some(next) = set_flag(Block::from_state_id(state), state, "extended", fully)
        {
            self.set_block_state(&position, next, BlockFlags::NOTIFY_ALL);
        }
        if unpowered_with_pair {
            connector.undock(self);
        }
    }

    /// `searchForPairs`: an extended connector pairs with the one it
    /// remembers, or with every extended connector within reach that
    /// stands elsewhere and is free, remembering the nearest; and with the
    /// connector three blocks ahead facing back, in the same block grid.
    fn search_pairs(
        self: &Arc<Self>,
        connectors: &[Arc<DockingConnectorBlockEntity>],
        index: usize,
        found: &mut Found,
    ) {
        let connector = &connectors[index];
        if !connector.is_extended() {
            return;
        }
        let position = connector.get_position();
        if let Some(other) = connector.other_position()
            && let Some(second) = connectors
                .iter()
                .position(|candidate| candidate.get_position() == other)
        {
            found.pair(index, second);
            return;
        }
        let Some(here) = self.dock_place(connector) else {
            return;
        };
        let mut closest = f64::MAX;
        for (second, other) in connectors.iter().enumerate() {
            if second == index || other.has_other() || !other.magnet_active() {
                continue;
            }
            let Some(there) = self.dock_place(other) else {
                continue;
            };
            if here.sub_level == there.sub_level {
                continue;
            }
            closest = closest.min((here.magnet - there.magnet).length());
            found.pair(index, second);
        }
        connector.lock().closest_pair_distance = closest;
        let step = here.points.to_offset();
        let ahead = position.offset(Vector3::new(step.x * 3, step.y * 3, step.z * 3));
        if let Some(second) = connectors
            .iter()
            .position(|candidate| candidate.get_position() == ahead)
            && connectors[second].is_extended()
            && facing(self.get_block_state_id(&ahead)) == Some(here.points.opposite())
        {
            found.pair(index, second);
        }
    }

    /// `DockingConnectorPair.dock`.
    fn dock(
        self: &Arc<Self>,
        first: &Arc<DockingConnectorBlockEntity>,
        second: &Arc<DockingConnectorBlockEntity>,
        force: bool,
    ) {
        if !first.is_extended() || !second.is_extended() {
            return;
        }
        let mut locked = first.feet_extended() && second.feet_extended();
        let (Some(here), Some(there)) = (self.dock_place(first), self.dock_place(second)) else {
            return;
        };
        let (turn, half) = Self::orientation_difference(&here, &there);
        let apart = here.tip - there.tip;
        let nearest = first
            .closest_pair_distance()
            .min(second.closest_pair_distance());
        // Not the closest pair either has: that one docks.
        if !force && apart.length_squared() > nearest * nearest * 2.0 {
            return;
        }
        let (first_state, second_state) = (first.lock().state, second.lock().state);
        if force
            || (turn.length_squared() < ANGLE_TOLERANCE * ANGLE_TOLERANCE
                && apart.length_squared() < DISTANCE_TOLERANCE * DISTANCE_TOLERANCE)
        {
            if force {
                locked = true;
                first.lock().state = DockingState::Locking;
                second.lock().state = DockingState::Locking;
            } else if (first_state == DockingState::Locked && second_state == DockingState::Locked)
                != locked
            {
                docking_connector::toggle_lock_sound(
                    self,
                    &first.get_position(),
                    &second.get_position(),
                    locked,
                );
            }
            if here.sub_level != there.sub_level {
                // The connector on a sub-level, else the first, keeps the
                // lock's constraint: the crafts' target standing to each
                // other, as the two face, and their present one.
                let first_keeps = here.sub_level.is_some() || there.sub_level.is_none();
                // `this.target.mul(blockOrientation1).mul(blockOrientation2.conjugate())`:
                // the quaternion `getRelativeOrientationDifference` just
                // left there, the half turn, times the connectors' relative
                // way, which leaves two crafts facing each other as they are.
                let target = hamilton(
                    half,
                    hamilton(
                        here.points.get_rotation(),
                        conjugate(there.points.get_rotation()),
                    ),
                );
                let relative = hamilton(conjugate(here.orientation), there.orientation);
                let apart_in_second = rotate(conjugate(there.orientation), apart);
                let smoother = |keeps: bool, target: [f32; 4], apart: Vector3<f64>| {
                    keeps.then_some(Smoother {
                        target,
                        relative_position: apart,
                        relative_orientation: relative,
                        lerp: 0.0,
                    })
                };
                let uuid_of = |id: u32| self.lock_sublevels().uuid_of(id);
                let (here_uuid, there_uuid) =
                    (here.sub_level.map(uuid_of), there.sub_level.map(uuid_of));
                first.set_dock(
                    self,
                    second,
                    there_uuid,
                    locked,
                    smoother(first_keeps, target, apart_in_second),
                );
                second.set_dock(
                    self,
                    first,
                    here_uuid,
                    locked,
                    smoother(!first_keeps, conjugate(target), apart_in_second * -1.0),
                );
                return;
            }
            first.set_dock(self, second, None, locked, None);
            second.set_dock(self, first, None, locked, None);
        } else if first_state == DockingState::Locking && second_state == DockingState::Locking {
            first.undock(self);
        }
    }

    /// `getRelativeOrientationDifference`: how far the two connectors
    /// stand from any half turn of each other, as the small turn that
    /// would bring them there, in the world; and the half turn it measured
    /// from, which `dock` finds its target with.
    fn orientation_difference(here: &Place, there: &Place) -> (Vector3<f64>, [f32; 4]) {
        let second_to_first = hamilton(
            conjugate(here.orientation),
            hamilton(there.orientation, there.points.get_rotation()),
        );
        let relative = hamilton(here.points.get_rotation(), conjugate(second_to_first));
        let half = nearest_half_turn(relative);
        let residual = hamilton(relative, conjugate(half));
        let turn = rotate(
            here.orientation,
            Vector3::new(
                f64::from(residual[0]),
                f64::from(residual[1]),
                f64::from(residual[2]),
            ) * 2.0,
        );
        (turn, half)
    }

    /// Where `connector` stands.
    fn dock_place(&self, connector: &Arc<DockingConnectorBlockEntity>) -> Option<Place> {
        let position = connector.get_position();
        let points = connector.facing_of(self)?;
        let tip_local = connector.tip_position(points);
        let manager = self.lock_sublevels();
        let Some(sub_level) = manager.sublevel_at(&position) else {
            return Some(Place {
                sub_level: None,
                orientation: [0.0, 0.0, 0.0, 1.0],
                tip: tip_local,
                tip_local,
                magnet: connector.magnet_position(points),
                points,
            });
        };
        Some(Place {
            orientation: manager.pose_of(sub_level)?.orientation,
            tip: manager.parked_to_world(tip_local)?,
            tip_local,
            magnet: manager.parked_to_world(connector.magnet_position(points))?,
            sub_level: Some(sub_level),
            points,
        })
    }

    /// The connector as the physics takes its end of a pair: its magnet
    /// position in its own frame, its `closestPairDistance`, and the way it
    /// faces as `Direction.getRotation`.
    fn dock_end(
        &self,
        connector: &Arc<DockingConnectorBlockEntity>,
    ) -> Option<(MagnetEnd, f32, [f32; 4])> {
        let position = connector.get_position();
        let points = connector.facing_of(self)?;
        let magnet = connector.magnet_position(points);
        let manager = self.lock_sublevels();
        let centre = |pivot: Option<Vector3<f64>>| {
            coords(&(magnet - pivot.unwrap_or(Vector3::new(0.0, 0.0, 0.0))))
        };
        let end = match manager.sublevel_at(&position) {
            Some(sublevel) => MagnetEnd::SubLevel {
                sublevel,
                centre: centre(Some(manager.pivot_of(sublevel)?)),
                moment: connector.moment(points),
            },
            None => MagnetEnd::World {
                centre: centre(None),
                moment: connector.moment(points),
            },
        };
        Some((
            end,
            connector.closest_pair_distance() as f32,
            points.get_rotation(),
        ))
    }

    /// The lock's constraint `connector` keeps, as `ConstraintSmoother
    /// .step` sets it: the frames lerped from where the crafts stand to
    /// where they dock, by how far the feet have come out.
    fn dock_frame(self: &Arc<Self>, connector: &Arc<DockingConnectorBlockEntity>) -> Option<Dock> {
        let smoother = connector.smoother()?;
        let other = connector.other_connector(self)?;
        let here = self.dock_place(connector)?;
        let there = self.dock_place(&other)?;
        // `attachConstraints` asserts this connector's craft: the one with
        // a constraint is on a sub-level.
        let base = here.sub_level?;
        let manager = self.lock_sublevels();
        let seat = coords(&(here.tip_local - manager.pivot_of(base)?));
        let other_tip =
            there.tip_local + smoother.relative_position * f64::from(1.0 - smoother.lerp);
        let glue = match there.sub_level {
            Some(plate) => coords(&(other_tip - manager.pivot_of(plate)?)),
            None => coords(&other_tip),
        };
        Some(Dock {
            base: Some(base),
            plate: there.sub_level,
            seat,
            turn: slerp(
                smoother.relative_orientation,
                smoother.target,
                (smoother.lerp * 2.0).clamp(0.0, 1.0),
            ),
            glue,
        })
    }
}

/// `updateState`: a powered connector that is fully out looks for a pair,
/// and holds one it has; unpowered, it has none.
fn update_state(data: &mut ConnectorData) {
    if data.powered {
        if data.state != DockingState::Locked && data.extension.value == 1.0 {
            data.state = if data.other.is_some() {
                DockingState::Locking
            } else {
                DockingState::Extended
            };
        }
    } else {
        data.state = DockingState::Unpowered;
    }
}

/// The pairs a tick's search found, by the connectors' indexes.
#[derive(Default)]
struct Found {
    pairs: Vec<(usize, usize)>,
}

impl Found {
    /// `MagnetMap.tryAddPair`: the pair of connectors `a` and `b`, either
    /// way round, once.
    fn pair(&mut self, a: usize, b: usize) {
        let (a, b) = (a.min(b), a.max(b));
        if !self.pairs.contains(&(a, b)) {
            self.pairs.push((a, b));
        }
    }
}

/// `SimMathUtils.clampQuaternionToGrid` over `GridQuats.REAL.opposite()`:
/// the half turn nearest `relative`, with the sign of each of its parts
/// taken as `relative` has it, so that dividing by it takes the nearest
/// half turn off.
fn nearest_half_turn(relative: [f32; 4]) -> [f32; 4] {
    const OPPOSITE_GRID: [[f32; 4]; 6] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
        ],
        [
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
        ],
        [
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            0.0,
        ],
    ];
    let signs = relative.map(|value| if value < 0.0 { -1.0 } else { 1.0 });
    let flattened = [
        relative[0] * signs[0],
        relative[1] * signs[1],
        relative[2] * signs[2],
        relative[3] * signs[3],
    ];
    let mut best = OPPOSITE_GRID[0];
    let mut distance = f32::INFINITY;
    for candidate in OPPOSITE_GRID {
        let current = (0..4)
            .map(|axis| (flattened[axis] - candidate[axis]).powi(2))
            .sum::<f32>();
        if current < distance {
            distance = current;
            best = candidate;
        }
    }
    [
        best[0] * signs[0],
        best[1] * signs[1],
        best[2] * signs[2],
        best[3] * signs[3],
    ]
}

/// `as [f32; 3]`.
const fn coords(at: &Vector3<f64>) -> [f32; 3] {
    [at.x as f32, at.y as f32, at.z as f32]
}
