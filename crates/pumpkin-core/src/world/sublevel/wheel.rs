//! Offroad's wheel mount suspension, steering, braking, and traction on
//! sub-levels.
//!
//! Ported from `WheelMountBlockEntity.sable$physicsTick` and
//! `computeMaxExtensionToTerrain` in `dev.ryanhcode.offroad.content.blocks.wheel_mount`.

use std::sync::Arc;

use pumpkin_data::BlockDirection;
use pumpkin_data::block_properties::Axis;
use pumpkin_sublevel::TICK_DT;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::clip::{ClipBlock, ClipContext, ClipFluid};

use super::{SubLevelManager, World, rotate};
use crate::block::blocks::redstone::get_redstone_power;
use crate::mods::offroad::wheel_mount::{self, TireSpec, WheelMountBlockEntity};

/// `WheelMountBlockEntity.MAX_ALLOWED_EXTENSION`.
const MAX_ALLOWED_EXTENSION: f64 = 0.65;
/// `computeMaxExtensionToTerrain` downward ray length.
const RAY_LENGTH: f64 = 5.0;

/// `WheelMountBlockEntity.fudgeFriction`: gives a slight grip even on ice.
fn fudge_friction(real_value: f64) -> f64 {
    if real_value < 1.0 {
        0.1 + 0.9 * real_value
    } else {
        real_value
    }
}

/// Rotates a horizontal vector `(v.x, 0, v.z)` around Y by `yaw` radians
/// (`JOML Vector3d.rotateY`).
fn rotate_y(v: Vector3<f64>, yaw: f64) -> Vector3<f64> {
    let (sin, cos) = yaw.sin_cos();
    Vector3::new(v.x * cos + v.z * sin, v.y, -v.x * sin + v.z * cos)
}

/// Inverse quaternion rotation (`pose.transformNormalInverse`).
fn rotate_inverse(q: [f32; 4], v: Vector3<f64>) -> Vector3<f64> {
    rotate([-q[0], -q[1], -q[2], q[3]], v)
}

/// Ground contact produced by casting 3 rays along `normalD` (`i = -1, 0, +1`).
#[derive(Debug, Clone, Copy)]
struct TerrainCastResult {
    max_extension: f64,
    hit_normal: Vector3<f64>,
    block_friction: f64,
}

/// Inputs to `WheelMountBlockEntity.sable$physicsTick` force computation.
#[derive(Debug, Clone, Copy)]
struct WheelPhysicsInput {
    max_extension: f64,
    suspension_strength: i32,
    normal_mass: f64,
    radius: f64,
    minimum_friction: f64,
    surface_friction: f64,
    brake_strength: f64,
    kinetic_speed: f64,
    local_velocity: Vector3<f64>,
    local_hit_normal: Vector3<f64>,
    normal_d: Vector3<f64>,
    side_d: Vector3<f64>,
}

/// Exact port of `WheelMountBlockEntity.sable$physicsTick` force math, returning
/// the local-space impulse vector to apply at `blockPos.relative(facing).getCenter()`.
fn compute_local_impulse(input: &WheelPhysicsInput) -> Option<Vector3<f64>> {
    let dt = f64::from(TICK_DT);
    let rest = MAX_ALLOWED_EXTENSION;
    if input.max_extension > rest + input.radius + 0.25 {
        return None;
    }

    let effective_strength = f64::from(input.suspension_strength.max(1));
    let normal_mass_scaling = (input.normal_mass / effective_strength).min(1.0) * 10.0;
    let strength_mul = effective_strength * normal_mass_scaling * 2.0;
    let spring_strength = effective_strength * normal_mass_scaling * 40.0;
    let damping_strength = effective_strength * normal_mass_scaling;

    let distance = (rest / 6.0) + input.max_extension;
    let spring_length = (distance - input.radius).clamp(0.0, rest);
    let damping_force = -input.local_velocity.y * damping_strength;
    let spring_force = ((rest - spring_length) * spring_strength + damping_force) * dt;

    let mut force = input.local_hit_normal * spring_force;

    let touching_friction = fudge_friction(input.surface_friction).max(input.minimum_friction);
    let surface_braking = touching_friction.min(1.0);
    let braking_friction_strength = (0.075 + input.brake_strength * 0.3) * surface_braking;

    let longitudinal = (input.local_velocity.dot(&input.normal_d)
        * -braking_friction_strength
        * strength_mul
        * dt)
        + (input.kinetic_speed * (1.0 - input.brake_strength) * surface_braking * 1.75 * dt);
    let lateral =
        input.local_velocity.dot(&input.side_d) * -0.6 * touching_friction * strength_mul * dt;

    force = force + input.normal_d * longitudinal + input.side_d * lateral;
    Some(force)
}

/// Casts 3 downward rays at `i = -1, 0, +1` along `normal_d` from
/// `wheel_pos_center` (transformed to world space), matching
/// `WheelMountBlockEntity.computeMaxExtensionToTerrain`.
fn cast_terrain(
    world: &World,
    hub_world: Vector3<f64>,
    normal_d_world: Vector3<f64>,
    orient: [f32; 4],
) -> TerrainCastResult {
    let mut min_extension = RAY_LENGTH;
    let mut min_normal = Vector3::new(0.0, 1.0, 0.0);
    let mut min_friction = 1.0;

    let down_world = rotate(orient, Vector3::new(0.0, -1.0, 0.0)).normalize();

    for i in -1..=1 {
        let start = hub_world + normal_d_world * f64::from(i);
        let end = start + down_world * RAY_LENGTH;
        let hit = world.clip(&ClipContext::new(
            start,
            end,
            ClipBlock::Collider,
            ClipFluid::None,
        ));
        if hit.is_miss {
            continue;
        }
        let delta_world = hit.location - start;
        let delta_local = rotate_inverse(orient, delta_world);
        if delta_local.y > 0.0 {
            continue;
        }
        if delta_world.length() < 0.05 {
            continue;
        }
        let dist = -delta_local.y;
        if dist <= 1.0e-5 {
            continue;
        }
        let face_off = hit.direction.to_offset();
        let hit_normal_world = Vector3::new(
            f64::from(face_off.x),
            f64::from(face_off.y),
            f64::from(face_off.z),
        );
        let hit_normal_local = rotate_inverse(orient, hit_normal_world);
        if hit_normal_local.y < 0.5 {
            continue;
        }
        if dist < min_extension {
            min_extension = dist;
            min_normal = hit_normal_world;
            let block = world.get_block(&hit.block_pos);
            // Sable's PhysicsBlockPropertyHelper: slipperiness 0.6 -> ~1.0 friction, ice 0.98 -> low friction.
            min_friction = f64::from((1.0 - block.slipperiness) / 0.4).clamp(0.0, 1.0);
        }
    }

    TerrainCastResult {
        max_extension: min_extension,
        hit_normal: min_normal,
        block_friction: min_friction,
    }
}

impl World {
    /// Applies `WheelMountBlockEntity.sable$physicsTick` for every mounted
    /// `offroad:wheel_mount` riding on a sub-level.
    pub(super) fn tick_wheel_mounts(self: &Arc<Self>) {
        if !wheel_mount::any_loaded() {
            return;
        }
        {
            let manager = self.lock_sublevels();
            if manager.is_empty() {
                return;
            }
        }

        let mut mounts: Vec<(Arc<WheelMountBlockEntity>, BlockPos)> = Vec::new();
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                if WheelMountBlockEntity::of(entity).is_some() {
                    let pos = entity.get_position();
                    if SubLevelManager::is_plot_chunk(pos.chunk_position())
                        && let Some(mount) = wheel_mount::wheel_mount_at(self, &pos)
                    {
                        mounts.push((mount, pos));
                    }
                }
            }
        }
        if mounts.is_empty() {
            return;
        }

        for (mount, pos) in mounts {
            let Some(TireSpec {
                radius,
                minimum_friction,
            }) = mount.equipped_tire_spec()
            else {
                continue;
            };
            let state_id = self.get_block_state_id(&pos);
            let Some(facing) = wheel_mount::facing_of(state_id) else {
                continue;
            };

            let (chasing_yaw, suspension_strength) = {
                let st = mount.lock_state();
                (st.chasing_yaw, st.suspension_strength)
            };

            // Positive axis normal for axle (`sideD`) and perpendicular rolling
            // direction (`normalD`), rotated by `chasingYaw`.
            let (side_base, normal_base) = match facing.to_axis() {
                Axis::X => (Vector3::new(1.0, 0.0, 0.0), Vector3::new(0.0, 0.0, 1.0)),
                _ => (Vector3::new(0.0, 0.0, 1.0), Vector3::new(1.0, 0.0, 0.0)),
            };
            let side_d = rotate_y(side_base, chasing_yaw);
            let normal_d = rotate_y(normal_base, chasing_yaw);

            let wheel_center_local = pos.offset(facing.to_offset()).to_centered_f64();

            let (sub_id, hub_world, orient) = {
                let manager = self.lock_sublevels();
                let Some(sub_id) = manager.containing(&pos) else {
                    continue;
                };
                let hub_world = manager
                    .parked_to_world(wheel_center_local)
                    .unwrap_or(wheel_center_local);
                let orient = manager
                    .orientation_of(sub_id)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                (sub_id, hub_world, orient)
            };

            let normal_d_world = rotate(orient, normal_d).normalize();
            let cast = cast_terrain(self, hub_world, normal_d_world, orient);

            let up_pos = pos.up();
            let (up_block, up_state) = self.get_block_and_state(&up_pos);
            let brake_strength =
                f64::from(get_redstone_power(up_block, up_state, self, &up_pos, BlockDirection::Up))
                    / 15.0;

            let speed = f64::from(mount.speed());
            let kinetic_speed = if facing.to_axis() == Axis::X {
                speed
            } else {
                -speed
            };

            let hub_pt = [hub_world.x as f32, hub_world.y as f32, hub_world.z as f32];
            let up_world = rotate(orient, Vector3::new(0.0, 1.0, 0.0)).normalize();
            let up_arr = [up_world.x as f32, up_world.y as f32, up_world.z as f32];

            let mut manager = self.lock_sublevels();
            let Some(inv_normal_mass) = manager.inverse_normal_mass(sub_id, hub_pt, up_arr) else {
                continue;
            };
            let Some(vel_arr) = manager.velocity_at_point(sub_id, hub_pt) else {
                continue;
            };
            let world_vel = Vector3::new(
                f64::from(vel_arr[0]),
                f64::from(vel_arr[1]),
                f64::from(vel_arr[2]),
            );
            let local_vel = rotate_inverse(orient, world_vel);
            let local_hit_normal = rotate_inverse(orient, cast.hit_normal);

            let impulse_local = compute_local_impulse(&WheelPhysicsInput {
                max_extension: cast.max_extension,
                suspension_strength,
                normal_mass: 1.0 / f64::from(inv_normal_mass.max(1.0e-5)),
                radius,
                minimum_friction,
                surface_friction: cast.block_friction,
                brake_strength,
                kinetic_speed,
                local_velocity: local_vel,
                local_hit_normal,
                normal_d,
                side_d,
            });

            if let Some(local_j) = impulse_local {
                let world_j = rotate(orient, local_j);
                manager.shove(
                    sub_id,
                    hub_pt,
                    [world_j.x as f32, world_j.y as f32, world_j.z as f32],
                );
                drop(manager);
                mount.lock_state().extension = cast.max_extension;
            } else {
                drop(manager);
                mount.lock_state().extension = MAX_ALLOWED_EXTENSION;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_suspension_pushes_upward_and_scales_with_normal_mass() {
        let base = WheelPhysicsInput {
            max_extension: 1.0,
            suspension_strength: 10,
            normal_mass: 5.0,
            radius: 15.5 / 16.0,
            minimum_friction: 0.0,
            surface_friction: 1.0,
            brake_strength: 0.0,
            kinetic_speed: 0.0,
            local_velocity: Vector3::new(0.0, 0.0, 0.0),
            local_hit_normal: Vector3::new(0.0, 1.0, 0.0),
            normal_d: Vector3::new(0.0, 0.0, 1.0),
            side_d: Vector3::new(1.0, 0.0, 0.0),
        };
        let light = compute_local_impulse(&base).expect("grounded");
        assert!(light.y > 0.0);

        let heavy = compute_local_impulse(&WheelPhysicsInput {
            normal_mass: 10.0,
            ..base
        })
        .expect("grounded");
        assert!(heavy.y > light.y);

        assert!(
            compute_local_impulse(&WheelPhysicsInput {
                max_extension: 3.0,
                ..base
            })
            .is_none(),
            "airborne wheel applies no impulse"
        );
    }

    #[test]
    fn tire_friction_opposes_lateral_slip_and_brakes_or_drives_longitudinally() {
        let base = WheelPhysicsInput {
            max_extension: 1.0,
            suspension_strength: 10,
            normal_mass: 10.0,
            radius: 15.5 / 16.0,
            minimum_friction: 0.0,
            surface_friction: 1.0,
            brake_strength: 1.0,
            kinetic_speed: 0.0,
            local_velocity: Vector3::new(4.0, 0.0, 5.0),
            local_hit_normal: Vector3::new(0.0, 1.0, 0.0),
            normal_d: Vector3::new(0.0, 0.0, 1.0),
            side_d: Vector3::new(1.0, 0.0, 0.0),
        };
        let sliding = compute_local_impulse(&base).expect("grounded");
        assert!(sliding.x < 0.0, "lateral friction must oppose +X slip");
        assert!(sliding.z < 0.0, "brake must oppose +Z travel");

        let driven = compute_local_impulse(&WheelPhysicsInput {
            brake_strength: 0.0,
            kinetic_speed: 64.0,
            local_velocity: Vector3::new(0.0, 0.0, 0.0),
            ..base
        })
        .expect("grounded");
        assert!(driven.z > 0.0, "positive kinetic speed must drive along +Z");
    }
}
