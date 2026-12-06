//! Create's `ContraptionCollider` (6.0.10) for the entities the server moves.
//!
//! Ported from `com.simibubi.create.content.contraptions.ContraptionCollider`
//! and `ContraptionHandler` (MIT licensed, Copyright (c) The Create Team /
//! The Creators of Create).
//!
//! At the end of every tick, each non-player entity near a contraption is
//! collided with its blocks in the contraption's own frame: pushed out of
//! them, and carried along by the surface it stands on. Players are left
//! alone: Create's client collides its own player and reports where it went.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_data::Block;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::block_properties::Axis;
use pumpkin_data::entity::EntityType;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::entity::{ColliderFrame, ControlledContraptionEntity, block_pos_containing, rotate_vec};
use super::obb::{Collider, Matrix3d, OrientedBB, collide_many};
use crate::entity::EntityBase;
use crate::entity::projectile::is_projectile;
use crate::mods::create::contraption::seat::SeatEntity;
use crate::mods::glue::GlueEntity;
use crate::world::World;

type Vec3 = Vector3<f64>;

/// `VecHelper.CENTER_OF_ORIGIN`: what contraption blocks turn about.
const CENTER_OF_ORIGIN: Vec3 = Vector3::new(0.5, 0.5, 0.5);

/// A client lerps a mob a third of the way to its last packet every tick
/// (`LivingEntity.lerpPositionAndRotationStep`), so it trails what moves at a
/// steady speed by two ticks. That much of the contraption's motion is sent
/// ahead of what it carries.
const LERP_LEAD_TICKS: f64 = 2.0;

/// Half a pixel under the surface. A client has no physics for a mob and its
/// `ContraptionCollider` only pushes up, so a rider is sent low and put on the
/// contraption there.
const SYNC_SINK: f64 = 0.03125;

/// `AbstractContraptionEntity.ContraptionRotationState`: how the contraption
/// is turned from the world, one angle per axis.
#[allow(clippy::struct_field_names)]
struct RotationState {
    x_rotation: f32,
    y_rotation: f32,
    z_rotation: f32,
    second_y_rotation: f32,
}

impl RotationState {
    /// `ControlledContraptionEntity.getRotationState`: it turns about one axis.
    const fn of(axis: Axis, angle: f32) -> Self {
        let mut state = Self {
            x_rotation: 0.0,
            y_rotation: 0.0,
            z_rotation: 0.0,
            second_y_rotation: 0.0,
        };
        match axis {
            Axis::X => state.x_rotation = angle,
            Axis::Y => state.y_rotation = angle,
            Axis::Z => state.z_rotation = angle,
        }
        state
    }

    /// `asMatrix`: the world turned into the contraption.
    fn as_matrix(&self) -> Matrix3d {
        let mut matrix = Matrix3d::IDENTITY;
        if self.x_rotation != 0.0 {
            matrix = matrix.multiply(Matrix3d::x_rotation(-self.x_rotation.to_radians()));
        }
        if self.y_rotation != 0.0 {
            matrix = matrix.multiply(Matrix3d::y_rotation(-self.y_rotation.to_radians()));
        }
        if self.z_rotation != 0.0 {
            matrix = matrix.multiply(Matrix3d::z_rotation(-self.z_rotation.to_radians()));
        }
        matrix
    }

    fn has_vertical_rotation(&self) -> bool {
        self.x_rotation != 0.0 || self.z_rotation != 0.0
    }
}

/// `ContraptionHandler.tick`, from `LevelTickEvent.Post`: every contraption's
/// neighbourhood, once the block entities have moved them.
pub fn tick(world: &Arc<World>) {
    for entity in world.entities.load().iter() {
        let Some(contraption) = entity
            .cast_any()
            .downcast_ref::<ControlledContraptionEntity>()
        else {
            continue;
        };
        let Some(frame) = contraption.collider_frame() else {
            continue;
        };
        collide_entities(world, contraption, &frame);
    }
}

fn collide_entities(
    world: &Arc<World>,
    contraption: &ControlledContraptionEntity,
    frame: &ColliderFrame,
) {
    // What it moved since the last pass is this tick's motion.
    let contraption_motion = frame
        .prev_anchor
        .map_or(Vector3::default(), |prev| frame.anchor.sub(&prev));
    let rotation = RotationState::of(frame.axis, frame.angle);
    let rotation_matrix = rotation.as_matrix();
    let mut dense_viable = Vec::new();

    for entity in world.get_entities_at_box(
        &frame
            .world_bounds()
            .expand_all(2.0)
            .expand_towards(0.0, 32.0, 0.0),
    ) {
        if !can_collide_with(&entity) {
            continue;
        }
        collide_entity(
            world,
            contraption,
            frame,
            contraption_motion,
            &rotation,
            rotation_matrix,
            &mut dense_viable,
            &entity,
        );
    }
}

/// `AbstractContraptionEntity.canCollideWith` for the server's entities: the
/// players are Create's client's, and what cannot be pushed is left alone.
fn can_collide_with(entity: &Arc<dyn EntityBase>) -> bool {
    let other = entity.get_entity();
    if entity.get_player().is_some()
        || other.no_physics.load(Ordering::Relaxed)
        || other.has_vehicle()
    {
        return false;
    }
    // Hanging entities, minecarts (no mounted contraptions here) and armor
    // stands, whose piston push reaction is IGNORE.
    let id = other.entity_type.id;
    let unpushable = [
        EntityType::ITEM_FRAME.id,
        EntityType::GLOW_ITEM_FRAME.id,
        EntityType::PAINTING.id,
        EntityType::LEASH_KNOT.id,
        EntityType::MINECART.id,
        EntityType::CHEST_MINECART.id,
        EntityType::COMMAND_BLOCK_MINECART.id,
        EntityType::FURNACE_MINECART.id,
        EntityType::HOPPER_MINECART.id,
        EntityType::SPAWNER_MINECART.id,
        EntityType::TNT_MINECART.id,
        EntityType::ARMOR_STAND.id,
    ];
    if unpushable.contains(&id) {
        return false;
    }
    !entity.cast_any().is::<GlueEntity>()
        && !entity.cast_any().is::<SeatEntity>()
        && !is_projectile(other.entity_type)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn collide_entity(
    world: &Arc<World>,
    contraption: &ControlledContraptionEntity,
    frame: &ColliderFrame,
    contraption_motion: Vec3,
    rotation: &RotationState,
    rotation_matrix: Matrix3d,
    dense_viable: &mut Vec<Collider>,
    entity: &Arc<dyn EntityBase>,
) {
    let other = entity.get_entity();
    let yaw_offset = rotation.second_y_rotation;

    // Transform entity position and motion to local space
    let entity_position = other.pos.load();
    let entity_bounds = other.bounding_box.load();
    let motion = other.velocity.load();
    let position = get_world_to_local_translation(
        entity_position,
        entity_bounds,
        frame.anchor,
        rotation_matrix,
        yaw_offset,
    );

    let motion = rotation_matrix.transform(motion.sub(&contraption_motion));

    // Prepare entity bounds
    let local_bb = entity_bounds.shift(position).expand_all(1.0e-7);
    let obb = OrientedBB::new(&local_bb, rotation_matrix);

    // Find 'nearby' individual block shapes to collide with
    let mut collidable = Vec::new();
    get_potentially_collided_shapes(
        frame,
        &local_bb.expand_towards(motion.x, motion.y, motion.z),
        &mut collidable,
    );

    let result = collide_many(
        &collidable,
        dense_viable,
        &obb,
        motion,
        max_up_step(entity),
        !rotation.has_vertical_rotation(),
    );

    // Resolve collision
    let mut entity_motion = other.velocity.load();
    let entity_motion_no_temporal = entity_motion;
    let collision_normal = result.normal;
    let collision_location = result.location;
    let total_response = result.response;
    let mut surface_collision = result.surface_collision;
    let hard_collision = total_response != Vector3::default();
    let temporal_collision = result.temporal_response != 1.0;
    let motion_response = if temporal_collision {
        scaled(
            motion.normalize(),
            motion.length() * result.temporal_response,
        )
    } else {
        motion
    };

    let motion_response = rotation_matrix
        .transform_transposed(motion_response)
        .add(&contraption_motion);
    let mut total_response = rotate_vec(
        rotation_matrix.transform_transposed(total_response),
        f64::from(yaw_offset),
        Axis::Y,
    );
    let collision_normal = rotate_vec(
        rotation_matrix.transform_transposed(collision_normal),
        f64::from(yaw_offset),
        Axis::Y,
    )
    .normalize();
    let collision_location = rotate_vec(
        rotation_matrix.transform_transposed(collision_location),
        f64::from(yaw_offset),
        Axis::Y,
    );

    let mut bounce = 0.0;
    let mut slide = 0.0;

    if collision_location != Vector3::default() {
        let bounds = other.bounding_box.load();
        let center = bounds.min.add(&bounds.max).multiply(0.5, 0.5, 0.5);
        let mut collision_location =
            collision_location.add(&entity_position.add(&center).multiply(0.5, 0.5, 0.5));
        if temporal_collision {
            collision_location.y += motion_response.y;
        }

        let pos = block_pos_containing(frame.to_local(entity_position));
        if let Some(&state_id) = frame.blocks.get(&pos)
            && Block::from_state_id(state_id).has_tag(&tag::Block::MINECRAFT_CLIMBABLE)
        {
            surface_collision = true;
            total_response.y += 0.1;
        }

        let pos = block_pos_containing(frame.to_local(collision_location));
        if let Some(&state_id) = frame.blocks.get(&pos) {
            let block = Block::from_state_id(state_id);
            bounce = bounce_multiplier(block);
            slide = f64::from((block.slipperiness - 0.6).max(0.0));
        }
    }

    let has_normal = collision_normal != Vector3::default();
    let any_collision = hard_collision || temporal_collision;

    if bounce > 0.0
        && has_normal
        && any_collision
        && bounce_entity(frame, entity, collision_normal, bounce, contraption_motion)
    {
        world.play_sound_fine(
            Sound::BlockSlimeBlockFall,
            SoundCategory::Blocks,
            &other.pos.load(),
            0.5,
            1.0,
        );
        return;
    }

    if temporal_collision {
        let ideal_vertical_motion = motion_response.y;
        if ideal_vertical_motion != entity_motion.y {
            entity_motion.y = ideal_vertical_motion;
            other.velocity.store(entity_motion);
        }
    }

    if hard_collision {
        let horizontal_epsilon = 1.0 / 128.0;
        if entity_motion.x != 0.0
            && total_response.x.abs() > horizontal_epsilon
            && (entity_motion.x > 0.0) == (total_response.x < 0.0)
        {
            entity_motion.x = 0.0;
        }
        if entity_motion.y != 0.0
            && total_response.y != 0.0
            && (entity_motion.y > 0.0) == (total_response.y < 0.0)
        {
            entity_motion.y = contraption_motion.y;
        }
        if entity_motion.z != 0.0
            && total_response.z.abs() > horizontal_epsilon
            && (entity_motion.z > 0.0) == (total_response.z < 0.0)
        {
            entity_motion.z = 0.0;
        }
    }

    if bounce == 0.0
        && slide > 0.0
        && has_normal
        && any_collision
        && rotation.has_vertical_rotation()
    {
        let slide_factor =
            Vector3::new(collision_normal.x, 0.0, collision_normal.z).length() * 1.25;
        let motion_in = Vector3::new(0.0, entity_motion_no_temporal.y * 0.9, 0.0)
            .add(&Vector3::new(0.0, -0.01, 0.0));
        let slide_normal = collision_normal
            .cross(&motion_in.cross(&collision_normal))
            .normalize();
        entity_motion = entity_motion.multiply(0.85, 0.0, 0.85).add(
            &scaled(
                slide_normal,
                (0.2 + slide) * motion_in.length() * slide_factor,
            )
            .add(&Vector3::new(0.0, -0.1 - collision_normal.y * 0.125, 0.0)),
        );
    }

    if !hard_collision && !surface_collision {
        return;
    }

    let allowed_movement = collide(world, entity, other.bounding_box.load(), total_response);
    other.set_pos(entity_position.add(&allowed_movement));
    let entity_position = other.pos.load();

    // `entity.hurtMarked = true`: makes the tracker send this entity every
    // tick. Clients lerp mobs over three ticks, so the `update_interval`
    // cadence left them sinking into a fast-moving contraption.
    other.velocity_dirty.store(true, Ordering::SeqCst);

    if surface_collision {
        contraption.register_colliding(other.entity_id);
        if let Some(living) = entity.get_living_entity() {
            living.fall_distance.store(0.0);
        }
        let can_walk = bounce != 0.0 || slide == 0.0;
        if can_walk || !rotation.has_vertical_rotation() {
            if can_walk {
                other.on_ground.store(true, Ordering::Relaxed);
            }
            if other.entity_type.id == EntityType::ITEM.id {
                entity_motion = entity_motion.multiply(0.5, 1.0, 0.5);
            }
        }
        let contact_point_motion = contact_point_motion(frame, contraption_motion, entity_position);
        let allowed_movement = collide(
            world,
            entity,
            other.bounding_box.load(),
            contact_point_motion,
        );
        other.set_pos(Vector3::new(
            entity_position.x + allowed_movement.x,
            entity_position.y,
            entity_position.z + allowed_movement.z,
        ));
        if entity.get_living_entity().is_some()
            && let Some(tracked) = world.entity_tracker.get_tracked_entity(other.entity_id)
        {
            // A tick's height of motion low besides the half pixel: when the
            // client's ticks and the packets' arrivals fall out of step, its
            // lerp swings that far either side of the floor, and only the
            // swing below it can be lifted back.
            let sink = SYNC_SINK + contact_point_motion.y.abs();
            tracked.set_sync_lead(
                contact_point_motion
                    .multiply(LERP_LEAD_TICKS, LERP_LEAD_TICKS, LERP_LEAD_TICKS)
                    .sub(&Vector3::new(0.0, sink, 0.0)),
            );
        }
    }

    other.velocity.store(entity_motion);
}

fn scaled(v: Vec3, factor: f64) -> Vec3 {
    v.multiply(factor, factor, factor)
}

/// `BlockHelper.getBounceMultiplier`.
fn bounce_multiplier(block: &Block) -> f64 {
    if block == &Block::SLIME_BLOCK {
        0.8
    } else if block.has_tag(&tag::Block::MINECRAFT_BEDS) {
        0.66 * 0.8
    } else {
        0.0
    }
}

/// `Entity.maxUpStep`: living things step up by their attribute, nothing else does.
fn max_up_step(entity: &Arc<dyn EntityBase>) -> f32 {
    entity.get_living_entity().map_or(0.0, |living| {
        living.get_attribute_value(&Attributes::GENERIC_STEP_HEIGHT) as f32
    })
}

/// `ContraptionCollider.bounceEntity`.
fn bounce_entity(
    frame: &ColliderFrame,
    entity: &Arc<dyn EntityBase>,
    normal: Vec3,
    factor: f64,
    contraption_motion: Vec3,
) -> bool {
    // `isSuppressingBounce`
    if factor == 0.0 || entity.get_entity().is_sneaking() {
        return false;
    }
    let other = entity.get_entity();
    let contact_point_motion = contact_point_motion(frame, contraption_motion, other.pos.load());
    let motion = other.velocity.load().sub(&contact_point_motion);
    let deltav = scaled(normal, factor * 2.0 * motion.dot(&normal));
    if deltav.dot(&deltav) < 0.1 {
        return false;
    }
    other.velocity.store(other.velocity.load().sub(&deltav));
    true
}

/// `AbstractContraptionEntity.getContactPointMotion`: how much the point of
/// the contraption under `global_contact_point` moved this tick.
fn contact_point_motion(
    frame: &ColliderFrame,
    contraption_motion: Vec3,
    global_contact_point: Vec3,
) -> Vec3 {
    // `ControlledContraptionEntity`: a translating contraption's is its delta movement.
    if frame.translating {
        return contraption_motion;
    }
    // `prevPosInvalid`
    let Some(prev_anchor) = frame.prev_anchor else {
        return Vector3::default();
    };
    let local = frame.to_local_at(
        global_contact_point,
        f64::from(frame.prev_angle),
        prev_anchor,
    );
    let contact_point = frame.to_global_at(local, f64::from(frame.angle), prev_anchor);
    contact_point
        .sub(&global_contact_point)
        .add(&contraption_motion)
}

/// `ContraptionCollider.getWorldToLocalTranslation`.
fn get_world_to_local_translation(
    entity_position: Vec3,
    entity_bounds: BoundingBox,
    anchor_vec: Vec3,
    rotation_matrix: Matrix3d,
    yaw_offset: f32,
) -> Vec3 {
    let center_y = Vector3::new(0.0, (entity_bounds.max.y - entity_bounds.min.y) / 2.0, 0.0);
    world_to_local_pos(
        entity_position.add(&center_y),
        anchor_vec,
        rotation_matrix,
        yaw_offset,
    )
    .sub(&center_y)
    .sub(&entity_position)
}

/// `ContraptionCollider.worldToLocalPos`.
fn world_to_local_pos(
    world_pos: Vec3,
    anchor_vec: Vec3,
    rotation_matrix: Matrix3d,
    yaw_offset: f32,
) -> Vec3 {
    let local_pos = rotate_vec(
        world_pos.sub(&anchor_vec).sub(&CENTER_OF_ORIGIN),
        f64::from(-yaw_offset),
        Axis::Y,
    );
    rotation_matrix.transform(local_pos).add(&CENTER_OF_ORIGIN)
}

/// `ContraptionCollider.collide`, from `Entity.collide`: `movement` as far as
/// the world's blocks let it go, stepping up onto edges of at most the
/// entity's step height.
fn collide(
    world: &Arc<World>,
    entity: &Arc<dyn EntityBase>,
    aabb: BoundingBox,
    movement: Vec3,
) -> Vec3 {
    let collided = if movement.length_squared() == 0.0 {
        movement
    } else {
        collide_bounding_box(world, entity, movement, aabb)
    };
    let stopped_x = movement.x != collided.x;
    let stopped_y = movement.y != collided.y;
    let stopped_z = movement.z != collided.z;
    let max_up_step = f64::from(max_up_step(entity));
    if max_up_step > 0.0 && stopped_y && movement.y < 0.0 && (stopped_x || stopped_z) {
        let mut stepped = collide_bounding_box(
            world,
            entity,
            Vector3::new(movement.x, max_up_step, movement.z),
            aabb,
        );
        let step_up = collide_bounding_box(
            world,
            entity,
            Vector3::new(0.0, max_up_step, 0.0),
            aabb.expand_towards(movement.x, 0.0, movement.z),
        );
        if step_up.y < max_up_step {
            let alternative = collide_bounding_box(
                world,
                entity,
                Vector3::new(movement.x, 0.0, movement.z),
                aabb.shift(step_up),
            )
            .add(&step_up);
            if horizontal_distance_squared(alternative) > horizontal_distance_squared(stepped) {
                stepped = alternative;
            }
        }
        if horizontal_distance_squared(stepped) > horizontal_distance_squared(collided) {
            return stepped.add(&collide_bounding_box(
                world,
                entity,
                Vector3::new(0.0, -stepped.y + movement.y, 0.0),
                aabb.shift(stepped),
            ));
        }
    }
    collided
}

fn horizontal_distance_squared(v: Vec3) -> f64 {
    v.x * v.x + v.z * v.z
}

/// `Entity.collideBoundingBox`, against the blocks alone.
fn collide_bounding_box(
    world: &Arc<World>,
    entity: &Arc<dyn EntityBase>,
    movement: Vec3,
    aabb: BoundingBox,
) -> Vec3 {
    let (shapes, _) = world.get_block_collisions(
        aabb.expand_towards(movement.x, movement.y, movement.z),
        entity.as_ref(),
    );
    collide_with_shapes(movement, aabb, &shapes)
}

/// `Entity.collideWithShapes`.
fn collide_with_shapes(movement: Vec3, mut aabb: BoundingBox, shapes: &[BoundingBox]) -> Vec3 {
    if shapes.is_empty() {
        return movement;
    }
    let mut x = movement.x;
    let mut y = movement.y;
    let mut z = movement.z;
    if y != 0.0 {
        y = collide_axis(Axis::Y, &aabb, y, shapes);
        if y != 0.0 {
            aabb = aabb.shift(Vector3::new(0.0, y, 0.0));
        }
    }

    let z_first = x.abs() < z.abs();
    if z_first && z != 0.0 {
        z = collide_axis(Axis::Z, &aabb, z, shapes);
        if z != 0.0 {
            aabb = aabb.shift(Vector3::new(0.0, 0.0, z));
        }
    }

    if x != 0.0 {
        x = collide_axis(Axis::X, &aabb, x, shapes);
        if !z_first && x != 0.0 {
            aabb = aabb.shift(Vector3::new(x, 0.0, 0.0));
        }
    }

    if !z_first && z != 0.0 {
        z = collide_axis(Axis::Z, &aabb, z, shapes);
    }

    Vector3::new(x, y, z)
}

/// `Shapes.collide`: `desired` along `axis`, as far as the boxes let `aabb` go.
fn collide_axis(axis: Axis, aabb: &BoundingBox, desired: f64, shapes: &[BoundingBox]) -> f64 {
    let mut desired = desired;
    for shape in shapes {
        if desired.abs() < 1.0e-7 {
            return 0.0;
        }
        desired = box_collide(axis, aabb, desired, shape);
    }
    desired
}

/// `VoxelShape.collide` for one box: the box holds `aabb` back only where
/// they overlap on the other axes, and only by a face ahead of it.
fn box_collide(axis: Axis, aabb: &BoundingBox, desired: f64, block: &BoundingBox) -> f64 {
    let others = match axis {
        Axis::X => [Axis::Y, Axis::Z],
        Axis::Y => [Axis::X, Axis::Z],
        Axis::Z => [Axis::X, Axis::Y],
    };
    if (coordinate(aabb.max, others[0]) - 1.0e-7 <= coordinate(block.min, others[0])
        || coordinate(aabb.min, others[0]) + 1.0e-7 >= coordinate(block.max, others[0]))
        || (coordinate(aabb.max, others[1]) - 1.0e-7 <= coordinate(block.min, others[1])
            || coordinate(aabb.min, others[1]) + 1.0e-7 >= coordinate(block.max, others[1]))
    {
        return desired;
    }
    let allowed = if desired > 0.0 {
        coordinate(block.min, axis) - coordinate(aabb.max, axis)
    } else {
        coordinate(block.max, axis) - coordinate(aabb.min, axis)
    };
    if desired > 0.0 {
        if allowed >= 0.0 {
            desired.min(allowed)
        } else {
            desired
        }
    } else if allowed <= 0.0 {
        desired.max(allowed)
    } else {
        desired
    }
}

const fn coordinate(v: Vec3, axis: Axis) -> f64 {
    match axis {
        Axis::X => v.x,
        Axis::Y => v.y,
        Axis::Z => v.z,
    }
}

/// `ContraptionCollider.getPotentiallyCollidedShapes`: the collision boxes of
/// the contraption's blocks around `local_bb`, where they are on the contraption.
fn get_potentially_collided_shapes(
    frame: &ColliderFrame,
    local_bb: &BoundingBox,
    out: &mut Vec<Collider>,
) {
    let height = local_bb.max.y - local_bb.min.y;
    let width = local_bb.max.x - local_bb.min.x;
    let horizontal_factor = if height > width && width != 0.0 {
        height / width
    } else {
        1.0
    };
    let vertical_factor = if width > height && height != 0.0 {
        width / height
    } else {
        1.0
    };
    let block_scan_bb =
        local_bb
            .expand_all(0.5)
            .expand(horizontal_factor, vertical_factor, horizontal_factor);
    let min = block_pos_containing(block_scan_bb.min);
    let max = block_pos_containing(block_scan_bb.max);

    for pos in BlockPos::iterate(min, max) {
        let Some(&state_id) = frame.blocks.get(&pos) else {
            continue;
        };
        let offset = pos.0.to_f64();
        for shape in state_id.to_state().get_block_collision_shapes() {
            out.push(Collider {
                center: shape
                    .min
                    .add(&shape.max)
                    .multiply(0.5, 0.5, 0.5)
                    .add(&offset),
                extents: shape.max.sub(&shape.min).multiply(0.5, 0.5, 0.5),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aabb(min: [f64; 3], max: [f64; 3]) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(min[0], min[1], min[2]),
            Vector3::new(max[0], max[1], max[2]),
        )
    }

    #[test]
    fn the_world_is_moved_into_a_turned_contraptions_frame() {
        // The contraption is turned a quarter about Y: what stands east of the
        // anchor is south of it on the contraption.
        let rotation = RotationState::of(Axis::Y, 90.0);
        let translation = get_world_to_local_translation(
            Vector3::new(11.5, 64.0, -3.5),
            aabb([11.2, 64.0, -3.8], [11.8, 64.8, -3.2]),
            Vector3::new(10.0, 64.0, -4.0),
            rotation.as_matrix(),
            rotation.second_y_rotation,
        );
        let local = Vector3::new(11.5, 64.0, -3.5).add(&translation);
        assert!(
            (local.x - 0.5).abs() < 1.0e-6 && (local.z - 1.5).abs() < 1.0e-6,
            "{local:?}"
        );
        assert!(local.y.abs() < 1.0e-6, "{local:?}");
    }

    #[test]
    fn a_box_is_held_back_by_a_block_ahead_and_left_alone_beside_one() {
        let mob = aabb([0.0, 0.0, 0.0], [0.6, 1.8, 0.6]);
        let wall = [aabb([1.0, 0.0, 0.0], [2.0, 1.0, 1.0])];
        assert_eq!(
            collide_with_shapes(Vector3::new(0.5, 0.0, 0.0), mob, &wall),
            Vector3::new(0.4, 0.0, 0.0)
        );
        let floor = [aabb([0.0, -1.0, 0.0], [1.0, 0.0, 1.0])];
        assert_eq!(
            collide_with_shapes(Vector3::new(0.0, -0.2, 0.0), mob, &floor),
            Vector3::default()
        );
        let beside = [aabb([2.0, -1.0, 0.0], [3.0, 0.0, 1.0])];
        assert_eq!(
            collide_with_shapes(Vector3::new(0.0, -0.2, 0.0), mob, &beside),
            Vector3::new(0.0, -0.2, 0.0)
        );
    }

    #[test]
    fn a_block_ahead_stops_the_move_unless_the_box_rises_above_it() {
        let mob = aabb([0.0, 0.0, 0.0], [0.6, 1.8, 0.6]);
        let step = [aabb([1.0, 0.0, 0.0], [2.0, 0.5, 1.0])];
        assert_eq!(
            collide_with_shapes(Vector3::new(0.5, -0.1, 0.0), mob, &step),
            Vector3::new(0.4, -0.1, 0.0)
        );
        // Stepped up by the 0.6 step height, the same move goes through.
        assert_eq!(
            collide_with_shapes(Vector3::new(0.5, 0.6, 0.0), mob, &step),
            Vector3::new(0.5, 0.6, 0.0)
        );
    }
}
