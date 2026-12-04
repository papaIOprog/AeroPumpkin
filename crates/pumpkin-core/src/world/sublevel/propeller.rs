//! The propellers on sub-levels: what the physics is fed every tick, and
//! what their airflow does to what stands in it.
//!
//! `BlockEntitySubLevelPropellerActor.sable$physicsTick` queues a propeller's
//! scaled thrust as a point force at its block; `PropellerActorBehaviour
//! .pushEntities` pushes what stands in its column. `A:` is
//! `dev.eriksonn.aeronautics.content`.

use std::sync::Arc;

use pumpkin_sublevel::Thrust;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

use super::{SubLevelManager, World, rotate};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::contraption::propeller::{AIRFLOW_FRICTION, AIRFLOW_LIFETIME, Propeller};

/// `PropellerActorBehaviour.MAX_ACCELERATION`.
const MAX_ACCELERATION: f64 = 5.0;

/// A propeller on a sub-level, as the tick found it: where its block is
/// in the world, the way it pushes in the world, and the sub-level it
/// stands on.
struct Found {
    sublevel: u32,
    at: Vector3<f64>,
    direction: Vector3<f64>,
}

impl World {
    /// The propellers' pushes the physics takes this tick.
    pub(super) fn propeller_thrusts(self: &Arc<Self>) -> Vec<Thrust> {
        let mut thrusts = Vec::new();
        let manager = self.lock_sublevels();
        if manager.is_empty() {
            return thrusts;
        }
        drop(manager);
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                let Some(propeller) =
                    crate::mods::create::contraption::propeller::propeller_of(entity)
                else {
                    continue;
                };
                if !propeller.active() {
                    continue;
                }
                let Some(found) = self.found_propeller(propeller) else {
                    continue;
                };
                let scaled = self.scaled_thrust(propeller, &found);
                thrusts.push(Thrust {
                    sublevel: found.sublevel,
                    point: [found.at.x as f32, found.at.y as f32, found.at.z as f32],
                    force: [
                        (found.direction.x * scaled) as f32,
                        (found.direction.y * scaled) as f32,
                        (found.direction.z * scaled) as f32,
                    ],
                });
            }
        }
        thrusts
    }

    /// Where a propeller stands, and which way it pushes there; `None` in
    /// the world, where nothing is pushed.
    fn found_propeller(self: &Arc<Self>, propeller: &dyn Propeller) -> Option<Found> {
        let position = propeller.position();
        let manager = self.lock_sublevels();
        let sublevel = manager.containing(&position)?;
        let centre = position.to_centered_f64();
        let at = manager.parked_to_world(centre).unwrap_or(centre);
        let direction = turned(&manager, sublevel, propeller.thrust_direction(self));
        Some(Found {
            sublevel,
            at,
            direction,
        })
    }

    /// `BlockEntityPropeller.getScaledThrust`: the thrust along the way it
    /// pushes, less what the moving sub-level's wind takes
    /// (`getAirflowScaling`), by the air pressure where it is.
    fn scaled_thrust(self: &Arc<Self>, propeller: &dyn Propeller, found: &Found) -> f64 {
        let airflow = propeller.airflow(self);
        let scaling = self.airflow_scaling(airflow, found);
        let pressure = f64::from(self.lock_sublevels().air_pressure_at(found.at.y as f32));
        -propeller.thrust(self) * scaling * pressure.min(1.0)
    }

    /// `getAirflowScaling`: the share of its airflow a sub-level moving
    /// with the wind still feels; 1 in the world or standing still.
    fn airflow_scaling(self: &Arc<Self>, airflow: f64, found: &Found) -> f64 {
        let manager = self.lock_sublevels();
        if airflow.abs() <= 0.001 {
            return 1.0;
        }
        let Some(velocity) = manager.velocity_of(found.sublevel) else {
            return 1.0;
        };
        ((airflow + velocity.dot(&found.direction)) / airflow).clamp(0.0, 1.0)
    }

    /// `PropellerActorBehaviour.pushEntities` for every propeller: what
    /// stands in its airflow is pushed along it, the harder the closer to
    /// its plane, unless a block is in the way.
    pub(super) fn push_propeller_air(self: &Arc<Self>) {
        let manager = self.lock_sublevels();
        if manager.is_empty() {
            return;
        }
        drop(manager);
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                let Some(propeller) =
                    crate::mods::create::contraption::propeller::propeller_of(entity)
                else {
                    continue;
                };
                if propeller.active()
                    && let Some(found) = self.found_propeller(propeller)
                {
                    push_entities(self, propeller, &found);
                }
            }
        }
    }
}

/// `direction`, turned as its sub-level stands: a block on a sub-level
/// pushes the way its sub-level has it face.
fn turned(manager: &SubLevelManager, sublevel: u32, direction: Vector3<f64>) -> Vector3<f64> {
    manager
        .orientation_of(sublevel)
        .map_or(direction, |orientation| rotate(orientation, direction))
}

/// `PropellerActorBehaviour.pushEntities`: the column's box is the layers'
/// rings swept from the propeller's plane to where the airflow dies out,
/// turned as the sub-level stands. Each entity in it is pushed along the
/// thrust, by how the airflow falls off with its distance from a layer's
/// plane and its distance from the axis; a block between them stops it.
fn push_entities(world: &Arc<World>, propeller: &dyn Propeller, found: &Found) {
    let layers = propeller.layers();
    if layers.is_empty() {
        return;
    }
    let flow_sign = f64::from((propeller.airflow_tick(world) as f32).signum());
    if flow_sign == 0.0 {
        return;
    }
    let range = propeller.particle_range(world);
    let radius = layers.iter().map(|(_, radius)| *radius).fold(0.0, f64::max);
    // The box's extent along the thrust: from the layers' planes to the
    // end of the airflow, whichever way it goes.
    let along = layers
        .iter()
        .map(|(offset, _)| *offset)
        .fold(f64::MAX, f64::min)
        .min(range.min(0.0))
        ..=layers
            .iter()
            .map(|(offset, _)| *offset)
            .fold(f64::MIN, f64::max)
            .max(range.max(0.0));
    let direction = found.direction.normalize();
    // Across the thrust: the ring's reach either way.
    let across = Vector3::new(
        (1.0 - direction.x * direction.x).sqrt() * radius,
        (1.0 - direction.y * direction.y).sqrt() * radius,
        (1.0 - direction.z * direction.z).sqrt() * radius,
    );
    let low = found.at - across + direction * *along.start();
    let high = found.at + across + direction * *along.end();
    let box_ = BoundingBox::new(
        Vector3::new(low.x.min(high.x), low.y.min(high.y), low.z.min(high.z)),
        Vector3::new(low.x.max(high.x), low.y.max(high.y), low.z.max(high.z)),
    );
    // `forceScale`: 0.55 is the acceleration that keeps living things
    // aloft; this scaling floats them at the edge of the airflow however
    // fast the propeller turns.
    let acceleration_scale =
        AIRFLOW_FRICTION * AIRFLOW_LIFETIME * 0.55 * propeller.airflow_tick(world);
    let pressure = f64::from(world.lock_sublevels().air_pressure_at(found.at.y as f32)).min(1.0);
    for entity in world.get_entities_at_box(&box_) {
        if left_alone(&entity) {
            continue;
        }
        let bounding = entity.get_entity().bounding_box.load();
        let at = bounding.min.add(&bounding.max) * 0.5;
        let relative = at.sub(&found.at);
        let along = relative.dot(&direction);
        let radial = relative.add(&(direction * -along)).length_squared();
        let mut force_scale = 0f64;
        let mut layer_distance = 0f64;
        for (offset, radius) in &layers {
            let distance = (along - offset) * flow_sign;
            if distance <= 0.0 || radial >= radius * radius {
                continue;
            }
            layer_distance = distance;
            force_scale = force_scale.max((-distance * AIRFLOW_FRICTION).exp());
        }
        if force_scale <= 0.0 {
            continue;
        }
        // A block between the entity and the layer's plane stops the
        // airflow.
        let start = at.add(&(direction * (-layer_distance * flow_sign)));
        if world.ray_trace_block(start, at, false).is_some() {
            continue;
        }
        let modifier = if entity
            .get_player()
            .is_some_and(|player| player.get_entity().is_sneaking())
        {
            0.125
        } else {
            1.0
        };
        let acceleration = acceleration_scale * modifier * force_scale * pressure;
        let velocity = entity.get_entity().velocity.load();
        let push = Vector3::new(
            (direction.x * acceleration - velocity.x).clamp(-MAX_ACCELERATION, MAX_ACCELERATION),
            (direction.y * acceleration - velocity.y).clamp(-MAX_ACCELERATION, MAX_ACCELERATION),
            (direction.z * acceleration - velocity.z).clamp(-MAX_ACCELERATION, MAX_ACCELERATION),
        ) * (1.0 / 8.0);
        entity.get_entity().velocity.store(velocity.add(&push));
        if let Some(living) = entity.get_living_entity() {
            living.fall_distance.store(0.0);
        }
    }
}

/// What a propeller's airflow leaves alone: contraptions and creative
/// flyers (diving boots are not ported).
fn left_alone(entity: &Arc<dyn EntityBase>) -> bool {
    entity
        .cast_any()
        .downcast_ref::<crate::mods::create::contraption::entity::ControlledContraptionEntity>()
        .is_some()
        || entity.get_player().is_some_and(Player::is_flying)
}
