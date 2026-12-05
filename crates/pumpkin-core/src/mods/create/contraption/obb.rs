//! Create's `ContinuousOBBCollider` and the types it runs on (6.0.10).
//!
//! A turning box swept against axis-aligned boxes, and the response of the
//! collision, if any. Ported from `com.simibubi.create.foundation.collision`
//! (MIT licensed, Copyright (c) The Create Team / The Creators of Create).

use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

type Vec3 = Vector3<f64>;

const U_A0: Vec3 = Vector3::new(1.0, 0.0, 0.0);
const U_A1: Vec3 = Vector3::new(0.0, 1.0, 0.0);
const U_A2: Vec3 = Vector3::new(0.0, 0.0, 1.0);

fn scaled(v: Vec3, factor: f64) -> Vec3 {
    v.multiply(factor, factor, factor)
}

/// `Math.signum`, which keeps zero at zero.
fn signum(value: f64) -> f64 {
    if value > 0.0 {
        1.0
    } else if value < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// `Matrix3d`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Matrix3d {
    pub m00: f64,
    pub m01: f64,
    pub m02: f64,
    pub m10: f64,
    pub m11: f64,
    pub m12: f64,
    pub m20: f64,
    pub m21: f64,
    pub m22: f64,
}

impl Matrix3d {
    /// `asIdentity`.
    pub const IDENTITY: Self = Self {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
        m20: 0.0,
        m21: 0.0,
        m22: 1.0,
    };

    /// `asXRotation`.
    pub fn x_rotation(radians: f32) -> Self {
        let mut matrix = Self::IDENTITY;
        if radians != 0.0 {
            let (s, c) = (radians.sin(), radians.cos());
            matrix.m22 = f64::from(c);
            matrix.m11 = f64::from(c);
            matrix.m21 = f64::from(s);
            matrix.m12 = f64::from(-s);
        }
        matrix
    }

    /// `asYRotation`.
    pub fn y_rotation(radians: f32) -> Self {
        let mut matrix = Self::IDENTITY;
        if radians != 0.0 {
            let (s, c) = (radians.sin(), radians.cos());
            matrix.m00 = f64::from(c);
            matrix.m22 = f64::from(c);
            matrix.m02 = f64::from(s);
            matrix.m20 = f64::from(-s);
        }
        matrix
    }

    /// `asZRotation`.
    pub fn z_rotation(radians: f32) -> Self {
        let mut matrix = Self::IDENTITY;
        if radians != 0.0 {
            let (s, c) = (radians.sin(), radians.cos());
            matrix.m00 = f64::from(c);
            matrix.m11 = f64::from(c);
            matrix.m01 = f64::from(-s);
            matrix.m10 = f64::from(s);
        }
        matrix
    }

    /// `multiply`.
    #[allow(clippy::many_single_char_names)]
    pub fn multiply(self, m: Self) -> Self {
        let Self {
            m00,
            m01,
            m02,
            m10,
            m11,
            m12,
            m20,
            m21,
            m22,
        } = self;
        Self {
            m00: m00 * m.m00 + m01 * m.m10 + m02 * m.m20,
            m01: m00 * m.m01 + m01 * m.m11 + m02 * m.m21,
            m02: m00 * m.m02 + m01 * m.m12 + m02 * m.m22,
            m10: m10 * m.m00 + m11 * m.m10 + m12 * m.m20,
            m11: m10 * m.m01 + m11 * m.m11 + m12 * m.m21,
            m12: m10 * m.m02 + m11 * m.m12 + m12 * m.m22,
            m20: m20 * m.m00 + m21 * m.m10 + m22 * m.m20,
            m21: m20 * m.m01 + m21 * m.m11 + m22 * m.m21,
            m22: m20 * m.m02 + m21 * m.m12 + m22 * m.m22,
        }
    }

    /// `transform`.
    pub fn transform(self, vec: Vec3) -> Vec3 {
        let Vec3 { x, y, z } = vec;
        Vec3::new(
            x * self.m00 + y * self.m01 + z * self.m02,
            x * self.m10 + y * self.m11 + z * self.m12,
            x * self.m20 + y * self.m21 + z * self.m22,
        )
    }

    /// `transformTransposed`.
    pub fn transform_transposed(self, vec: Vec3) -> Vec3 {
        let Vec3 { x, y, z } = vec;
        Vec3::new(
            x * self.m00 + y * self.m10 + z * self.m20,
            x * self.m01 + y * self.m11 + z * self.m21,
            x * self.m02 + y * self.m12 + z * self.m22,
        )
    }
}

/// One box of a `CollisionList`: where its center is and how far it reaches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Collider {
    pub center: Vec3,
    pub extents: Vec3,
}

/// `OrientedBB`: a box seen in a frame turned by `rotation`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OrientedBB {
    pub center: Vec3,
    pub extents: Vec3,
    pub rotation: Matrix3d,
}

impl OrientedBB {
    /// The box around `bb`, turned by `rotation`.
    pub fn new(bb: &BoundingBox, rotation: Matrix3d) -> Self {
        let extents = bb.max.sub(&bb.min);
        Self {
            center: bb.min.add(&bb.max).multiply(0.5, 0.5, 0.5),
            extents: extents.multiply(0.5, 0.5, 0.5),
            rotation,
        }
    }
}

/// What `collideMany` found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CollisionResponse {
    /// The box came to rest on a surface.
    pub surface_collision: bool,
    /// `collisionResponse`: how far to move for the boxes not to overlap it any more.
    pub response: Vec3,
    /// The normal of the surface hit first, with the overlap along it.
    pub normal: Vec3,
    /// Where that surface was touched, from the box's center.
    pub location: Vec3,
    /// The share of the motion that is free, `1` when it all is.
    pub temporal_response: f64,
}

/// `ContinuousOBBCollider.collideMany`: the `obb`, moving by `motion`, against
/// the `collidable` boxes. An overlap of at most `entity_max_step` upwards is
/// stepped onto rather than pushed out of. With `do_horizontal_pass`, a box
/// that slides along a slope is also pushed sideways to keep it off it.
#[allow(clippy::too_many_lines)]
pub(super) fn collide_many(
    collidable: &[Collider],
    dense_viable: &mut Vec<Collider>,
    obb: &OrientedBB,
    motion: Vec3,
    entity_max_step: f32,
    do_horizontal_pass: bool,
) -> CollisionResponse {
    let Vec3 {
        x: obb_center_x,
        y: obb_center_y,
        z: obb_center_z,
    } = obb.center;
    let Vec3 {
        x: extent_x,
        y: extent_y,
        z: extent_z,
    } = obb.extents;
    let rotation = obb.rotation;

    let (a00, a01, a02) = (rotation.m00.abs(), rotation.m01.abs(), rotation.m02.abs());
    let (a10, a11, a12) = (rotation.m10.abs(), rotation.m11.abs(), rotation.m12.abs());
    let (a20, a21, a22) = (rotation.m20.abs(), rotation.m21.abs(), rotation.m22.abs());

    // The extents of the AABB encompassing the OBB, in local space.
    let aabb_in_local_x = (a00 + a01 + a02) * extent_x + 0.5;
    let aabb_in_local_y = (a10 + a11 + a12) * extent_y + 0.5;
    let aabb_in_local_z = (a20 + a21 + a22) * extent_z + 0.5;

    // Filter down the list of potential colliders, accounting for the entity's motion.
    dense_viable.clear();
    dense_viable.extend(
        collidable
            .iter()
            .filter(|collider| {
                !(f64::abs(obb_center_x + motion.x - collider.center.x)
                    > collider.extents.x + aabb_in_local_x
                    || f64::abs(obb_center_y + motion.y - collider.center.y)
                        > collider.extents.y + aabb_in_local_y
                    || f64::abs(obb_center_z + motion.z - collider.center.z)
                        > collider.extents.z + aabb_in_local_z)
            })
            .copied(),
    );

    // No collisions
    if dense_viable.is_empty() {
        return CollisionResponse {
            surface_collision: false,
            response: Vector3::default(),
            normal: Vector3::default(),
            location: Vector3::default(),
            temporal_response: 1.0,
        };
    }

    let mut collision_response = Vector3::default();
    let mut location = Vector3::default();
    let mut normal = Vector3::default();
    let mut surface_collision = false;
    let mut temporal_response = 1.0;

    let u_b0 = Vector3::new(rotation.m00, rotation.m10, rotation.m20).normalize();
    let u_b1 = Vector3::new(rotation.m01, rotation.m11, rotation.m21).normalize();
    let u_b2 = Vector3::new(rotation.m02, rotation.m12, rotation.m22).normalize();

    // Motion in the entity's frame.
    let motion2 = rotation.transform_transposed(motion);

    // Re-use the same manifold object per collider check.
    let mut mf = SeparationManifold::new(u_b1);

    // Apply separation maths
    for horizontal_pass in [true, false] {
        let vertical_pass = !horizontal_pass || !do_horizontal_pass;

        if horizontal_pass && !do_horizontal_pass {
            continue;
        }

        for collider in dense_viable.iter() {
            let Vec3 {
                x: extents_x,
                y: extents_y,
                z: extents_z,
            } = collider.extents;
            let delta_x = obb_center_x + collision_response.x - collider.center.x;
            let delta_y = obb_center_y + collision_response.y - collider.center.y;
            let delta_z = obb_center_z + collision_response.z - collider.center.z;

            mf.reset();

            // Separate along A's local axes (global XYZ)
            let separated = mf.separate(
                U_A0,
                delta_x,
                extents_x,
                a00 * extent_x + a01 * extent_y + a02 * extent_z,
                motion.x,
                true,
            ) || mf.separate(
                U_A1,
                delta_y,
                extents_y,
                a10 * extent_x + a11 * extent_y + a12 * extent_z,
                motion.y,
                true,
            ) || mf.separate(
                U_A2,
                delta_z,
                extents_z,
                a20 * extent_x + a21 * extent_y + a22 * extent_z,
                motion.z,
                true,
            );
            if separated {
                continue;
            }

            let delta_entity_frame =
                rotation.transform_transposed(Vector3::new(delta_x, delta_y, delta_z));

            // Separate along B's local axes
            let separated = mf.separate(
                u_b0,
                delta_entity_frame.x,
                extents_x * a00 + extents_y * a10 + extents_z * a20,
                extent_x,
                motion2.x,
                false,
            ) || mf.separate(
                u_b1,
                delta_entity_frame.y,
                extents_x * a01 + extents_y * a11 + extents_z * a21,
                extent_y,
                motion2.y,
                false,
            ) || mf.separate(
                u_b2,
                delta_entity_frame.z,
                extents_x * a02 + extents_y * a12 + extents_z * a22,
                extent_z,
                motion2.z,
                false,
            );
            if separated {
                continue;
            }

            // If we reach here, the manifold has valid collision positions and normals.

            if vertical_pass && !surface_collision {
                surface_collision = true;
            }

            let mut time_of_impact = mf.time_of_impact();
            let is_temporal = time_of_impact > 0.0 && time_of_impact < 1.0;

            if !is_temporal && mf.is_discrete_collision {
                if mf.step_separation <= f64::from(entity_max_step) {
                    let sep = with_signed_epsilon(mf.step_separation);
                    collision_response =
                        collision_response.add(&scaled(mf.step_separation_axis, sep));
                } else {
                    let sep = with_signed_epsilon(mf.separation);
                    collision_response = collision_response.add(&scaled(mf.axis, sep));
                }
                time_of_impact = 0.0;
            }

            if time_of_impact >= 0.0 && temporal_response > time_of_impact {
                let scale = with_signed_epsilon(mf.normal_separation);
                normal = scaled(mf.normal_axis, scale);
                location = mf.collision;
            }

            if is_temporal && temporal_response > time_of_impact {
                temporal_response = time_of_impact;
            }
        }

        if vertical_pass {
            break;
        }

        let no_vertical_motion_response = temporal_response == 1.0;
        let no_vertical_collision = collision_response.y == 0.0;
        if no_vertical_collision && no_vertical_motion_response {
            break;
        }

        // Re-run collisions with horizontal offset
        collision_response.x *= 129.0 / 128.0;
        collision_response.z *= 129.0 / 128.0;
    }

    CollisionResponse {
        surface_collision,
        response: collision_response,
        normal,
        location,
        temporal_response,
    }
}

fn with_signed_epsilon(sep: f64) -> f64 {
    sep + signum(sep) * 1.0e-4
}

/// `ContinuousSeparationManifold`: how far two boxes overlap along each axis
/// they were tested on, and when a moving one first touches the other.
struct SeparationManifold {
    latest_collision_entry_time: f64,
    earliest_collision_exit_time: f64,
    is_discrete_collision: bool,

    collision: Vec3,

    step_separation_axis: Vec3,
    step_separation: f64,

    normal_axis: Vec3,
    normal_separation: f64,
    axis: Vec3,
    separation: f64,
}

impl SeparationManifold {
    const UNDEFINED: f64 = -1.0;

    fn new(step_separation_axis: Vec3) -> Self {
        Self {
            latest_collision_entry_time: Self::UNDEFINED,
            earliest_collision_exit_time: f64::MAX,
            is_discrete_collision: true,
            collision: Vector3::default(),
            step_separation_axis,
            step_separation: f64::MAX,
            normal_axis: Vector3::default(),
            normal_separation: f64::MAX,
            axis: Vector3::default(),
            separation: f64::MAX,
        }
    }

    /// Tests the axes' centers `tl` apart, a box of half size `r_a` against one of `r_b`
    /// moving towards it by `projected_motion`; `true` if not colliding along it.
    fn separate(
        &mut self,
        axis: Vec3,
        tl: f64,
        r_a: f64,
        r_b: f64,
        projected_motion: f64,
        axis_of_obj_a: bool,
    ) -> bool {
        let distance = tl.abs();
        let diff = distance - (r_a + r_b);

        let discrete_collision = diff <= 0.0;
        if !discrete_collision && signum(projected_motion) == signum(tl) {
            return true;
        }

        let s_tl = signum(tl);
        let separation = s_tl * diff.abs();

        if !discrete_collision {
            self.is_discrete_collision = false;

            // Missed on this axis, means we missed entirely.
            if separation.abs() > projected_motion.abs() {
                return true;
            }

            let entry_time = separation.abs() / projected_motion.abs();
            let exit_time = (diff + r_a.abs() + r_b.abs()) / projected_motion.abs();
            self.latest_collision_entry_time = entry_time.max(self.latest_collision_entry_time);
            self.earliest_collision_exit_time = exit_time.min(self.earliest_collision_exit_time);
        }

        if axis_of_obj_a && distance != 0.0 && -diff <= self.normal_separation.abs() {
            self.normal_axis = axis;
            self.normal_separation = separation;
        }

        let dot = self.step_separation_axis.dot(&axis);
        if dot != 0.0 && discrete_collision {
            let cross = axis.cross(&self.step_separation_axis);
            let dot_separation = signum(dot) * tl - (r_a + r_b);
            let mut step_separation = -dot_separation;

            if cross != Vector3::default() {
                let sep_vec = scaled(axis, dot_separation);
                let axis_plane = axis.cross(&cross);
                let step_plane = self.step_separation_axis.cross(&cross);
                let step_separation_vec = sep_vec.sub(&scaled(
                    axis_plane,
                    sep_vec.dot(&step_plane) / axis_plane.dot(&step_plane),
                ));
                step_separation = step_separation_vec.length();
                if self.step_separation.abs() > step_separation.abs() && step_separation != 0.0 {
                    self.step_separation = step_separation;
                }
            } else if self.step_separation.abs() > step_separation {
                self.step_separation = step_separation;
            }
        }

        if distance != 0.0 && -diff <= self.separation.abs() {
            self.axis = axis;
            self.separation = separation;
            let scale =
                signum(tl) * (if axis_of_obj_a { -r_a } else { -r_b }) - signum(separation) * 0.125;
            self.collision = scaled(axis, scale);
        }

        false
    }

    fn time_of_impact(&self) -> f64 {
        if self.latest_collision_entry_time == Self::UNDEFINED
            || self.latest_collision_entry_time > self.earliest_collision_exit_time
        {
            Self::UNDEFINED
        } else {
            self.latest_collision_entry_time
        }
    }

    fn reset(&mut self) {
        self.axis = Vector3::default();
        self.normal_axis = Vector3::default();
        self.separation = f64::MAX;
        self.step_separation = f64::MAX;
        self.normal_separation = f64::MAX;
        self.latest_collision_entry_time = -1.0;
        self.earliest_collision_exit_time = f64::MAX;
        self.is_discrete_collision = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_BLOCK: Collider = Collider {
        center: Vector3::new(0.5, 0.5, 0.5),
        extents: Vector3::new(0.5, 0.5, 0.5),
    };

    fn box_at(min: [f64; 3], max: [f64; 3]) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(min[0], min[1], min[2]),
            Vector3::new(max[0], max[1], max[2]),
        )
    }

    fn collide(bb: &BoundingBox, motion: Vec3) -> CollisionResponse {
        let mut dense = Vec::new();
        collide_many(
            &[FULL_BLOCK],
            &mut dense,
            &OrientedBB::new(bb, Matrix3d::IDENTITY),
            motion,
            0.6,
            true,
        )
    }

    #[test]
    fn a_box_falling_onto_a_block_stops_on_its_top() {
        // A 0.6 slab bottom at y = 1.02 (just above the block) falling by 0.3.
        let response = collide(
            &box_at([0.2, 1.02, 0.2], [0.8, 1.62, 0.8]),
            Vector3::new(0.0, -0.3, 0.0),
        );
        assert!(response.surface_collision);
        assert!(
            response.temporal_response > 0.0 && response.temporal_response < 1.0,
            "{response:?}"
        );
        // The motion up to the touch: 0.02 of 0.3.
        assert!(
            (response.temporal_response - 0.02 / 0.3).abs() < 1.0e-3,
            "{response:?}"
        );
        assert!(
            (response.normal.y - (0.02 + 1.0e-4)).abs() < 1.0e-9,
            "{response:?}"
        );
    }

    #[test]
    fn a_box_sunk_into_a_block_is_pushed_out_upwards() {
        // The same slab resting 0.1 inside the block: less than the step height, so it steps up.
        let response = collide(
            &box_at([0.2, 0.9, 0.2], [0.8, 1.5, 0.8]),
            Vector3::default(),
        );
        assert_eq!(response.temporal_response, 1.0);
        assert!(
            (response.response.y - (0.1 + 1.0e-4)).abs() < 1.0e-9,
            "{response:?}"
        );
        assert_eq!(response.response.x, 0.0);
    }

    #[test]
    fn a_box_beside_a_block_is_left_alone() {
        let response = collide(
            &box_at([1.2, 0.2, 0.2], [1.8, 0.8, 0.8]),
            Vector3::new(0.0, -0.1, 0.0),
        );
        assert_eq!(response.temporal_response, 1.0);
        assert_eq!(response.response, Vector3::default());
        assert!(!response.surface_collision);
    }

    #[test]
    fn a_box_too_deep_to_step_is_pushed_out_sideways() {
        // Sunk 0.7 into the block, off its center: too deep for the 0.6 step, so it leaves sideways.
        let response = collide(
            &box_at([0.5, 0.3, 0.2], [1.1, 0.9, 0.8]),
            Vector3::new(0.0, 0.0, 0.0),
        );
        assert!(response.response.x > 0.0, "{response:?}");
        assert_eq!(response.response.y, 0.0);
    }

    #[test]
    fn a_turned_box_is_collided_in_its_frame() {
        // The block turned 45 degrees about Y, seen from a slab that stands on it unturned:
        // the slab's corner reaches the block's face, so it is pushed up out of it.
        let rotation = Matrix3d::y_rotation(45.0f32.to_radians());
        let mut dense = Vec::new();
        let response = collide_many(
            &[FULL_BLOCK],
            &mut dense,
            &OrientedBB::new(&box_at([0.2, 0.9, 0.2], [0.8, 1.5, 0.8]), rotation),
            Vector3::default(),
            0.6,
            true,
        );
        assert!(response.response.y > 0.0, "{response:?}");
    }
}
