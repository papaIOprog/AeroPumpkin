//! The swivel bearings on sub-levels: the plate sub-level each one assembles
//! in front of it, the hinge between the two the physics is fed every tick,
//! and how the plate goes back into what holds the bearing.

use rustc_hash::FxHashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pumpkin_data::Block;
use pumpkin_data::BlockDirection;
use pumpkin_sublevel::Swivel;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use tracing::warn;

use super::lay::Into;
use super::sable::{Pose, conjugate};
use super::{World, rotate};
use crate::block::entities::BlockEntity;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::mods::simulated::swivel_bearing::{
    self, PLATE_BLOCK, SwivelBearingBlockEntity, SwivelPlateBlockEntity,
};

impl World {
    /// `SwivelBearingBlockEntity.assemble`: the blocks held to the one in
    /// front of the bearing at `bearing`, which faces `facing`, become a
    /// sub-level of their own, turning about that block's centre; with
    /// nothing in front, the plate alone stands there. The plate, the link
    /// block, is laid at the bearing's own place in the new plot and
    /// remembers the bearing. Returns the sub-level and the plate's parked
    /// position.
    pub fn assemble_swivel(
        self: &Arc<Self>,
        bearing: BlockPos,
        facing: BlockDirection,
    ) -> Result<(u32, BlockPos), String> {
        let front = bearing.offset(facing.to_offset());
        let pivot = front.to_centered_f64();
        let containing = {
            let manager = self.lock_sublevels();
            manager
                .sublevel_at(&bearing)
                .and_then(|id| manager.pose_of(id))
        };
        let link = Block::from_registry_key(PLATE_BLOCK)
            .and_then(|block| {
                with(
                    block,
                    block.default_state.id,
                    "facing",
                    direction_name(facing),
                )
            })
            .unwrap_or(Block::AIR.default_state.id);
        let (id, plate, link) = if self.get_block_state(&front).replaceable() {
            // Nothing to hold: the plate alone is the sub-level.
            self.set_block_state(&front, link, BlockFlags::NOTIFY_ALL);
            let include = FxHashSet::from_iter([front]);
            let id = self.assemble_region_about(
                front.0,
                front.0,
                Some(include),
                Vec::new(),
                Some(pivot),
            )?;
            let parked = self.parked_pivot(id).unwrap_or(front.0);
            (id, BlockPos(parked), None)
        } else {
            // `assembleFromSingleBlock(level, pos, toAssemble, false, false)`:
            // the bearing stays where it is, whatever holds it.
            let (blocks, glue) = self.gathered(front.0, Some(bearing.0), true)?;
            let (mut min, mut max) = (blocks[0], blocks[0]);
            for block in &blocks {
                min.x = min.x.min(block.x);
                min.y = min.y.min(block.y);
                min.z = min.z.min(block.z);
                max.x = max.x.max(block.x);
                max.y = max.y.max(block.y);
                max.z = max.z.max(block.z);
            }
            let include: FxHashSet<BlockPos> = blocks.iter().copied().map(BlockPos).collect();
            let id = self.assemble_region_about(min, max, Some(include), glue, Some(pivot))?;
            // The plate at the bearing's own place in the plot: one block
            // behind the pivot, which is the front block's centre.
            let parked = self.parked_pivot(id).unwrap_or(front.0);
            (id, BlockPos(parked - facing.to_offset()), Some(link))
        };
        // A bearing on a sub-level assembles its plate into that sub-level's
        // frame: the body takes the pose the pivot has there.
        if let Some(pose) = containing {
            let [rx, ry, rz] = pose.rotation_point;
            let world_pivot = Vector3::new(pose.position[0], pose.position[1], pose.position[2])
                + rotate(pose.orientation, pivot - Vector3::new(rx, ry, rz));
            self.lock_sublevels().set_body_pose(
                id,
                [world_pivot.x, world_pivot.y, world_pivot.z],
                pose.orientation,
            );
        }
        let parent_level = self.lock_sublevels().uuid_at(&bearing);
        // The plot's chunks come with the copy, so the plate and its link
        // to the bearing wait for them.
        let world = Arc::clone(self);
        tokio::spawn(async move {
            world
                .place_swivel_plate(id, plate, link, bearing, parent_level)
                .await;
        });
        Ok((id, plate))
    }

    /// The plot's pivot block of sub-level `id`, where its anchor block is
    /// parked.
    fn parked_pivot(&self, id: u32) -> Option<Vector3<i32>> {
        self.lock_sublevels()
            .pivot_of(id)
            .map(|pivot| pivot.floor_to_i32())
    }

    /// Lays the plate block `link`, if the plate is not there yet, at
    /// `plate` in sub-level `id`'s plot once the region is parked in it,
    /// and links it to the bearing at `bearing`.
    async fn place_swivel_plate(
        self: Arc<Self>,
        id: u32,
        plate: BlockPos,
        link: Option<pumpkin_data::BlockStateId>,
        bearing: BlockPos,
        parent_level: Option<uuid::Uuid>,
    ) {
        // The copy clears the plot's chunks before it parks the region, so
        // the plate waits until that is done.
        let deadline = Instant::now() + super::PLOT_CHUNK_TIMEOUT;
        loop {
            {
                let manager = self.lock_sublevels();
                if !manager.has(id) {
                    return;
                }
                if manager.is_ready(id) {
                    break;
                }
            }
            if Instant::now() >= deadline {
                warn!("sublevel {id}: its plate was never laid; the plot did not fill");
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let Some(link) = link {
            self.set_block_state(&plate, link, BlockFlags::NOTIFY_ALL);
        }
        self.swivel_plate_parent(plate, bearing, parent_level);
    }

    /// `SwivelBearingPlateBlockEntity.setParent`: the plate at `plate`
    /// remembers the bearing at `bearing`, on the sub-level `parent_level`
    /// if the bearing stands on one.
    pub fn swivel_plate_parent(
        &self,
        plate: BlockPos,
        bearing: BlockPos,
        parent_level: Option<uuid::Uuid>,
    ) {
        if let Some(entity) = self.get_block_entity(&plate)
            && let Some(plate) = SwivelPlateBlockEntity::of(&entity)
        {
            plate.set_parent(bearing, parent_level);
            self.sync_swivel(&entity);
        }
    }

    /// `SwivelBearingPlateBlockEntity.fixParentLinkingWhenMoved`: the
    /// bearing `entity` has just been moved to `position` by an assembly;
    /// its plate's link follows.
    pub(super) fn swivel_moved(&self, entity: &Arc<dyn BlockEntity>, position: &BlockPos) {
        let Some(bearing) = SwivelBearingBlockEntity::of(entity) else {
            return;
        };
        let Some(plate) = bearing.plate_position() else {
            return;
        };
        let parent_level = self.lock_sublevels().uuid_at(position);
        self.swivel_plate_parent(plate, *position, parent_level);
    }

    /// `sendData`: tells the clients of what the bearing or plate `entity`
    /// remembers, and keeps it with the chunk.
    pub fn sync_swivel(&self, entity: &Arc<dyn BlockEntity>) {
        let mut nbt = pumpkin_nbt::compound::NbtCompound::new();
        entity.write_nbt(&mut nbt);
        let position = entity.get_position();
        let mut full = nbt.clone();
        full.put_string("id", entity.resource_location().to_owned());
        full.put_int("x", position.0.x);
        full.put_int("y", position.0.y);
        full.put_int("z", position.0.z);
        self.add_block_entity_nbt(position, &full);
        self.tell_block_entity(position, entity.get_id(), &nbt);
    }

    /// `SwivelBearingBlockEntity.disassemble`: the plate sub-level `plate`
    /// is laid back into the frame of the bearing at `bearing`, unrotated as
    /// Simulated has it, its plate at `plate_pos` going to the bearing's
    /// place: into the sub-level the bearing stands on, or the world.
    pub fn lay_swivel(self: &Arc<Self>, plate: u32, plate_pos: BlockPos, bearing: BlockPos) {
        let into = self
            .lock_sublevels()
            .sublevel_at(&bearing)
            .map_or(Into::World, Into::SubLevel);
        let world = Arc::clone(self);
        tokio::spawn(async move {
            world.lay_plot(plate, into, plate_pos, bearing, 0).await;
        });
    }

    /// The swivel bearings' hinges for this tick's physics:
    /// `attachConstraints` with `updateServoCoefficients`'s motor, for every
    /// assembled bearing whose plate stands where it remembers it.
    pub(super) fn swivel_links(&self) -> Vec<Swivel> {
        let mut swivels = Vec::new();
        if !swivel_bearing::any_loaded() {
            return swivels;
        }
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                let Some(bearing) = SwivelBearingBlockEntity::of(entity) else {
                    continue;
                };
                let position = entity.get_position();
                let Some(plate) = bearing.plate_position() else {
                    continue;
                };
                let Some(points) = facing(self.get_block_state_id(&position)) else {
                    continue;
                };
                let plate_state = self.get_block_state_id(&plate);
                if Block::from_state_id(plate_state).name != PLATE_BLOCK {
                    continue;
                }
                let Some(plate_points) = facing(plate_state) else {
                    continue;
                };
                let servo = bearing.servo();
                let framed = {
                    let manager = self.lock_sublevels();
                    let base = manager.sublevel_at(&position);
                    let base_pose = base.and_then(|id| manager.pose_of(id));
                    let plate_id = bearing
                        .sub_level()
                        .and_then(|uuid| manager.id_of(uuid))
                        .filter(|id| manager.has(*id));
                    let plate_pivot = plate_id.and_then(|id| manager.pivot_of(id));
                    (base, base_pose, plate_id, plate_pivot)
                };
                let (base, base_pose, Some(plate_id), Some(plate_pivot)) = framed else {
                    continue;
                };
                let posed = base.is_none() || base_pose.is_some();
                if !posed {
                    continue;
                }
                // A bearing in the world hinges on the ground, at the
                // world's point; one on a sub-level at the point in its
                // own coordinates.
                let anchor = front_centre(&position, points);
                let attach =
                    front_centre(&plate, plate_points) - plate_pivot - offset(plate_points) * 0.001;
                swivels.push(Swivel {
                    base,
                    anchor: base_pose.map_or(axis(anchor), |pose| local(pose, anchor)),
                    axis: axis(offset(points)),
                    plate: plate_id,
                    attach: [attach.x as f32, attach.y as f32, attach.z as f32],
                    plate_axis: axis(offset(plate_points)),
                    goal: servo.goal,
                    stiffness: servo.stiffness,
                    damping: servo.damping,
                });
            }
        }
        swivels
    }
}

/// The centre of the block in front of `position`, the way `points` goes.
fn front_centre(position: &BlockPos, points: BlockDirection) -> Vector3<f64> {
    position.offset(points.to_offset()).to_centered_f64()
}

/// `points` as a vector.
fn offset(points: BlockDirection) -> Vector3<f64> {
    points.to_offset().to_f64()
}

const fn axis(vector: Vector3<f64>) -> [f32; 3] {
    [vector.x as f32, vector.y as f32, vector.z as f32]
}

/// A point of the frame `pose` shows, in the body's own coordinates.
fn local(pose: Pose, point: Vector3<f64>) -> [f32; 3] {
    let [rx, ry, rz] = pose.rotation_point;
    let back = rotate(
        conjugate(pose.orientation),
        point - Vector3::new(rx, ry, rz),
    );
    axis(back)
}
