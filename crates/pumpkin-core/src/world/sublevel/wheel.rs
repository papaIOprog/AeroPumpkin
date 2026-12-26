//! Offroad's wheel mount suspension, steering, braking, and traction on
//! sub-levels.
//!
//! Each mounted `offroad:wheel_mount` casts 3 downward rays spaced along its
//! axle (ignoring its own sub-level since the sub-level's blocks live in the
//! plotyard), computes a spring + damper normal impulse scaled by the body's
//! `inverse_normal_mass`, applies lateral anti-slip and longitudinal kinetic
//! drive / redstone braking impulses, and advances the tire's roll angle.

use std::f64::consts::PI;
use std::sync::Arc;

use pumpkin_sublevel::TICK_DT;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::clip::{ClipBlock, ClipContext, ClipFluid};

use super::{SubLevelManager, World, rotate};
use crate::block::blocks::redstone::get_redstone_power;
use crate::mods::offroad::wheel_mount::{self, TireSpec, WheelMountBlockEntity};

/// Maximum wheel steering deflection in radians (~35 degrees).
const MAX_STEER_RAD: f32 = 0.610_865_24;
/// Steering interpolation rate per tick.
const STEER_LERP: f32 = 0.25;
/// Spring stiffness scale per suspension-strength unit.
const SPRING_K_PER_STRENGTH: f32 = 1.6;
/// Damping ratio relative to critical damping.
const DAMPING_RATIO: f32 = 0.72;
/// Lateral slip cancellation responsiveness.
const LATERAL_GAIN: f32 = 10.0;
/// Longitudinal drive responsiveness.
const DRIVE_GAIN: f32 = 6.0;
/// Passive rolling resistance when coasting.
const COAST_DRAG: f32 = 0.15;

/// Ground contact produced by casting 3 rays along a wheel's axle.
#[derive(Debug, Clone, Copy)]
struct GroundHit {
    point: Vector3<f64>,
    distance: f64,
}

/// Pure suspension, traction, and braking impulse computation for one wheel
/// contact, given body point velocity and directional inverse normal masses.
#[derive(Debug, Clone, Copy)]
struct WheelContactInput {
    compression: f32,
    suspension_strength: i32,
    rpm: f32,
    brake: f32,
    spec: TireSpec,
    point_vel: Vector3<f64>,
    up: Vector3<f64>,
    forward: Vector3<f64>,
    lateral: Vector3<f64>,
    inv_mass_up: f32,
    inv_mass_fwd: f32,
    inv_mass_lat: f32,
}

#[derive(Debug, Clone, Copy)]
struct WheelImpulseOutput {
    impulse: Vector3<f64>,
    forward_speed: f64,
}

fn solve_wheel_impulse(input: &WheelContactInput) -> WheelImpulseOutput {
    let dt = TICK_DT;
    let m_up = 1.0 / input.inv_mass_up.max(1.0e-5);
    let m_fwd = 1.0 / input.inv_mass_fwd.max(1.0e-5);
    let m_lat = 1.0 / input.inv_mass_lat.max(1.0e-5);

    let v_up = input.point_vel.dot(&input.up) as f32;
    let v_fwd = input.point_vel.dot(&input.forward) as f32;
    let v_lat = input.point_vel.dot(&input.lateral) as f32;

    // Spring + damper suspension along local up (push-only, never pulls down).
    let k_spring = (input.suspension_strength.max(1) as f32) * SPRING_K_PER_STRENGTH;
    let k_damp = 2.0 * k_spring.sqrt() * DAMPING_RATIO;
    let accel_up = (input.compression * k_spring - v_up * k_damp).max(0.0);
    let j_up = (accel_up * dt * m_up).min(m_up * 12.0);

    // Friction cone limit proportional to the normal load.
    let max_lat = j_up * input.spec.lateral_grip;
    let j_lat = (-v_lat * m_lat * dt * LATERAL_GAIN).clamp(-max_lat, max_lat);

    let max_fwd = j_up * input.spec.max_friction;
    let j_fwd = if input.brake > 0.01 {
        let desired_stop = -v_fwd * m_fwd * input.brake.clamp(0.0, 1.0);
        desired_stop.clamp(-max_fwd, max_fwd)
    } else if input.rpm.abs() > 0.01 {
        let target_speed = (f64::from(input.rpm) / 60.0) * 2.0 * PI * input.spec.radius;
        let slip = target_speed as f32 - v_fwd;
        (slip * m_fwd * dt * DRIVE_GAIN * input.spec.grip).clamp(-max_fwd, max_fwd)
    } else {
        (-v_fwd * m_fwd * dt * COAST_DRAG).clamp(-max_fwd, max_fwd)
    };

    let impulse = input.up * f64::from(j_up)
        + input.lateral * f64::from(j_lat)
        + input.forward * f64::from(j_fwd);
    WheelImpulseOutput {
        impulse,
        forward_speed: f64::from(v_fwd),
    }
}

/// Rotates a horizontal vector `(v.x, v.y, v.z)` around `axis` (unit vector)
/// by `angle` radians (Rodrigues' rotation formula).
fn rotate_around_axis(v: Vector3<f64>, axis: Vector3<f64>, angle: f64) -> Vector3<f64> {
    let (sin, cos) = angle.sin_cos();
    v * cos + axis.cross(&v) * sin + axis * (axis.dot(&v) * (1.0 - cos))
}

/// Reads the directional redstone signal fed into `pos` from neighbor `pos + side`.
fn signal_from_side(world: &World, pos: &BlockPos, side: pumpkin_data::BlockDirection) -> u8 {
    let neighbor_pos = pos.offset(side.to_offset());
    let (block, state) = world.get_block_and_state(&neighbor_pos);
    get_redstone_power(block, state, world, &neighbor_pos, side)
}

/// Casts 3 downward rays spaced across the tire's axle width (`-w/2`, `0`, `+w/2`)
/// and returns the closest world block hit.
fn cast_three_rays(
    world: &World,
    hub: Vector3<f64>,
    axle: Vector3<f64>,
    down: Vector3<f64>,
    width: f64,
    max_distance: f64,
) -> Option<GroundHit> {
    let half_w = width * 0.5;
    let offsets = [-half_w, 0.0, half_w];
    let mut best: Option<GroundHit> = None;

    for offset in offsets {
        let start = hub + axle * offset;
        let end = start + down * max_distance;
        let hit = world.clip(&ClipContext::new(
            start,
            end,
            ClipBlock::Collider,
            ClipFluid::None,
        ));
        if hit.is_miss {
            continue;
        }
        let dist = (hit.location - start).length();
        if dist <= max_distance && best.is_none_or(|prev| dist < prev.distance) {
            best = Some(GroundHit {
                point: hit.location,
                distance: dist,
            });
        }
    }
    best
}

impl World {
    /// Applies suspension, steering, braking, and traction impulses for every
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

        // Collect wheel mounts parked on sub-levels first so we never hold
        // block_entities shard locks while mutating sub-level physics.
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
            let Some(spec) = mount.equipped_tire_spec() else {
                continue;
            };
            let state_id = self.get_block_state_id(&pos);
            let Some(facing) = wheel_mount::facing_of(state_id) else {
                continue;
            };

            let offset = facing.to_offset();
            let axle_local = Vector3::new(f64::from(offset.x), 0.0, f64::from(offset.z));
            let up_local = Vector3::new(0.0, 1.0, 0.0);
            let forward_local = up_local.cross(&axle_local);
            let left_dir = facing.rotate_counter_clockwise();
            let right_dir = facing.rotate_clockwise();

            // Redstone controls in parked sub-level space:
            // top signal = brake, left/right side signals = steering.
            let brake_sig = signal_from_side(self, &pos, pumpkin_data::BlockDirection::Up);
            let left_sig = signal_from_side(self, &pos, left_dir);
            let right_sig = signal_from_side(self, &pos, right_dir);
            let brake = f32::from(brake_sig) / 15.0;
            let steer_target = ((f32::from(left_sig) - f32::from(right_sig)) / 15.0) * MAX_STEER_RAD;

            let (steering_angle, suspension_strength) = {
                let mut st = mount.lock_state();
                st.brake = brake;
                st.steering_angle += (steer_target - st.steering_angle) * STEER_LERP;
                (st.steering_angle, st.suspension_strength)
            };

            // Transform wheel hub and steered basis into world coordinates.
            let (sub_id, hub_world, up_world, forward_world, axle_world) = {
                let manager = self.lock_sublevels();
                let Some(sub_id) = manager.containing(&pos) else {
                    continue;
                };
                let hub_local = pos.to_centered_f64() + axle_local * 0.5;
                let hub_world = manager.parked_to_world(hub_local).unwrap_or(hub_local);
                let orient = manager
                    .orientation_of(sub_id)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let up_w = rotate(orient, up_local).normalize();
                let steered_fwd_local =
                    rotate_around_axis(forward_local, up_local, f64::from(steering_angle));
                let steered_axle_local =
                    rotate_around_axis(axle_local, up_local, f64::from(steering_angle));
                let fwd_w = rotate(orient, steered_fwd_local).normalize();
                let axle_w = rotate(orient, steered_axle_local).normalize();
                (sub_id, hub_world, up_w, fwd_w, axle_w)
            };

            let max_len = spec.suspension_length + spec.radius;
            let down_world = up_world * -1.0;
            let rpm = mount.speed();

            if let Some(hit) = cast_three_rays(
                self,
                hub_world,
                axle_world,
                down_world,
                spec.width,
                max_len,
            ) {
                let compression =
                    ((max_len - hit.distance) / spec.suspension_length).clamp(0.0, 1.5) as f32;
                let hit_pt = [hit.point.x as f32, hit.point.y as f32, hit.point.z as f32];
                let up_arr = [up_world.x as f32, up_world.y as f32, up_world.z as f32];
                let fwd_arr = [
                    forward_world.x as f32,
                    forward_world.y as f32,
                    forward_world.z as f32,
                ];
                let lat_arr = [axle_world.x as f32, axle_world.y as f32, axle_world.z as f32];

                let mut manager = self.lock_sublevels();
                let Some(vel_arr) = manager.velocity_at_point(sub_id, hit_pt) else {
                    continue;
                };
                let Some(inv_up) = manager.inverse_normal_mass(sub_id, hit_pt, up_arr) else {
                    continue;
                };
                let inv_fwd = manager
                    .inverse_normal_mass(sub_id, hit_pt, fwd_arr)
                    .unwrap_or(inv_up);
                let inv_lat = manager
                    .inverse_normal_mass(sub_id, hit_pt, lat_arr)
                    .unwrap_or(inv_up);

                let solved = solve_wheel_impulse(&WheelContactInput {
                    compression,
                    suspension_strength,
                    rpm,
                    brake,
                    spec,
                    point_vel: Vector3::new(
                        f64::from(vel_arr[0]),
                        f64::from(vel_arr[1]),
                        f64::from(vel_arr[2]),
                    ),
                    up: up_world,
                    forward: forward_world,
                    lateral: axle_world,
                    inv_mass_up: inv_up,
                    inv_mass_fwd: inv_fwd,
                    inv_mass_lat: inv_lat,
                });

                manager.shove(
                    sub_id,
                    hit_pt,
                    [
                        solved.impulse.x as f32,
                        solved.impulse.y as f32,
                        solved.impulse.z as f32,
                    ],
                );
                drop(manager);

                let mut st = mount.lock_state();
                st.compression = compression.clamp(0.0, 1.0);
                st.on_ground = true;
                st.roll_angle =
                    (st.roll_angle + (solved.forward_speed * f64::from(TICK_DT) / spec.radius) as f32)
                        .rem_euclid(std::f32::consts::TAU);
                drop(st);
            } else {
                let mut st = mount.lock_state();
                st.compression = 0.0;
                st.on_ground = false;
                let omega = (rpm / 60.0) * std::f32::consts::TAU;
                st.roll_angle = (st.roll_angle + omega * TICK_DT).rem_euclid(std::f32::consts::TAU);
                drop(st);
            }

            mount.note_physics_sync(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard_tire() -> TireSpec {
        TireSpec {
            radius: 0.75,
            width: 0.625,
            suspension_length: 0.75,
            grip: 1.2,
            lateral_grip: 1.4,
            max_friction: 1.8,
        }
    }

    #[test]
    fn compressed_suspension_pushes_upward_and_scales_with_normal_mass() {
        let base = WheelContactInput {
            compression: 0.5,
            suspension_strength: 10,
            rpm: 0.0,
            brake: 0.0,
            spec: standard_tire(),
            point_vel: Vector3::new(0.0, 0.0, 0.0),
            up: Vector3::new(0.0, 1.0, 0.0),
            forward: Vector3::new(0.0, 0.0, 1.0),
            lateral: Vector3::new(1.0, 0.0, 0.0),
            inv_mass_up: 0.1,
            inv_mass_fwd: 0.1,
            inv_mass_lat: 0.1,
        };
        let light = solve_wheel_impulse(&base);
        assert!(light.impulse.y > 0.0);

        let heavy = solve_wheel_impulse(&WheelContactInput {
            inv_mass_up: 0.02, // 5x heavier normal mass
            ..base
        });
        assert!(heavy.impulse.y > light.impulse.y * 4.0);
    }

    #[test]
    fn tire_friction_opposes_lateral_slip_and_brakes_or_drives_longitudinally() {
        let sliding = solve_wheel_impulse(&WheelContactInput {
            compression: 0.6,
            suspension_strength: 10,
            rpm: 0.0,
            brake: 1.0,
            spec: standard_tire(),
            point_vel: Vector3::new(4.0, 0.0, 5.0),
            up: Vector3::new(0.0, 1.0, 0.0),
            forward: Vector3::new(0.0, 0.0, 1.0),
            lateral: Vector3::new(1.0, 0.0, 0.0),
            inv_mass_up: 0.1,
            inv_mass_fwd: 0.1,
            inv_mass_lat: 0.1,
        });
        assert!(sliding.impulse.x < 0.0, "lateral friction must oppose +X slip");
        assert!(sliding.impulse.z < 0.0, "brake must oppose +Z travel");

        let driven = solve_wheel_impulse(&WheelContactInput {
            compression: 0.6,
            suspension_strength: 10,
            rpm: 64.0,
            brake: 0.0,
            spec: standard_tire(),
            point_vel: Vector3::new(0.0, 0.0, 0.0),
            up: Vector3::new(0.0, 1.0, 0.0),
            forward: Vector3::new(0.0, 0.0, 1.0),
            lateral: Vector3::new(1.0, 0.0, 0.0),
            inv_mass_up: 0.1,
            inv_mass_fwd: 0.1,
            inv_mass_lat: 0.1,
        });
        assert!(driven.impulse.z > 0.0, "positive RPM must drive forward along +Z");
    }
}
