//! Simulated's merging glue: two glue blocks that draw two sub-levels
//! together into one craft.
//!
//! One glue stands on each of two sub-levels; the controller's draws the
//! lighter one in until it is laid into the heavier one's plot, turned to
//! fit. The client picks both ends and says so, and the server places the
//! pair. The controller's glue then works out where its partner has to
//! come, the physics draws it there (`World::merging_glue_links`), and once
//! it has arrived the glue asks for the merge (`World::merge_glued`).
//!
//! `S:` is `dev.simulated_team.simulated.content.blocks.merging_glue`.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_sublevel::Merge;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::{BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs};
use crate::entity::player::Player;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::mods::simulated::spring::{Placement, attached};
use crate::world::World;
use crate::world::sublevel::rotate;
use crate::world::sublevel::sable::{about_y, conjugate, hamilton, slerp, yaw};

/// The block and its block entity type, as the clients name them.
pub const ENTITY: &str = "simulated:merging_glue";
const BLOCK: &str = "simulated:merging_glue";

/// The tag of the items that place it: slime balls.
const GLUE_TAG: &str = "simulated:merging_glue";

/// `SimAssembly.mergingGlueRange`: how far apart the two blocks clicked
/// may be.
const RANGE: f64 = 4.0;
/// `PlaceMergingGluePacket.handle`: `canInteractWithBlock(childPos, 4)`.
const LINK_REACH: f64 = 4.0;
/// `MergingGlueBlockEntity.DURATION`: the ticks the partner is drawn in
/// over, and `WAIT_ASSEMBLE`, the ticks after that before the merge.
const DURATION: u32 = 10;
const WAIT_ASSEMBLE: u32 = 2;
/// `MergingGlueBlockEntity.tick`: a glue that has not merged by then gives
/// up.
const GIVE_UP: u32 = 10 * 20;

/// How many glues are loaded; none means the tick has nothing to do.
static LOADED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether any merging glue is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(std::sync::atomic::Ordering::Relaxed) > 0
}

/// Simulated's `MergingGlueBlock`, a `DirectionalBlock` that only lives on
/// a sturdy face.
pub struct MergingGlueBlock;

impl BlockMetadata for MergingGlueBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[BLOCK])
    }
}

impl BlockBehaviour for MergingGlueBlock {
    /// `canSurvive` by `canAttach`: what the glue is fastened to has a
    /// sturdy face towards it.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        attached(
            args.block_accessor,
            args.position,
            facing(args.state.id).unwrap_or(BlockDirection::North),
        )
    }

    /// `updateShape`: without what it was fastened to, the glue goes.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let points = facing(args.state_id).unwrap_or(BlockDirection::North);
        if args.direction == points.opposite() && !attached(args.world, args.position, points) {
            Block::AIR.default_state.id
        } else {
            args.state_id
        }
    }
}

/// Where the controller draws its partner to, and how it turns it there:
/// `startPartnerPosition`, `endPartnerPosition`, `startPartnerOrientation`
/// and `endPartnerOrientation`, with the quarter turns the merge lays the
/// absorbed sub-level's blocks out by.
#[derive(Debug, Clone, Copy)]
struct Drawing {
    start_seat: [f32; 3],
    end_seat: [f32; 3],
    start_turn: [f32; 4],
    end_turn: [f32; 4],
    turns: u8,
}

#[derive(Default)]
struct GlueData {
    /// `isController`: the glue that draws the other in.
    controller: bool,
    /// `partnerPosition`: the other glue, where it is parked.
    partner: Option<BlockPos>,
    /// `hasControllingValues` with what `startControlling` worked out.
    drawing: Option<Drawing>,
    /// `ageTicks`.
    age: u32,
}

/// Simulated's `MergingGlueBlockEntity`.
pub struct MergingGlueBlockEntity {
    position: BlockPos,
    data: Mutex<GlueData>,
}

impl MergingGlueBlockEntity {
    /// A fresh glue at `position`, as placing one leaves it.
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            position,
            data: Mutex::new(GlueData::default()),
        }
    }

    /// The glue behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> MutexGuard<'_, GlueData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `setPartnerPos`.
    pub fn set_partner(&self, partner: BlockPos) {
        self.lock().partner = Some(partner);
    }

    pub fn set_controller(&self, controller: bool) {
        self.lock().controller = controller;
    }

    /// `getCenter`.
    #[must_use]
    pub fn centre(&self, facing: BlockDirection) -> Vector3<f64> {
        centre(&self.position, facing)
    }

    /// `startControlling`: the controller works out where its partner has
    /// to come to, and how it has to be turned there, from the two
    /// sub-levels' poses as they are now.
    pub fn start_controlling(&self, world: &World, partner: &Self) {
        let manager = world.lock_sublevels();
        let Some(own) = manager
            .sublevel_at(&self.position)
            .and_then(|id| manager.pose_of(id))
        else {
            return;
        };
        let Some(other) = manager
            .sublevel_at(&partner.position)
            .and_then(|id| manager.pose_of(id))
        else {
            return;
        };
        drop(manager);
        let Some(points) = facing(world.get_block_state_id(&self.position)) else {
            return;
        };
        let Some(partner_points) = facing(world.get_block_state_id(&partner.position)) else {
            return;
        };
        let [px, py, pz] = own.position;
        let [qx, qy, qz] = other.position;
        let [rx, ry, rz] = own.rotation_point;
        let own_pivot = Vector3::new(rx, ry, rz);
        let [sx, sy, sz] = other.rotation_point;
        let partner_pivot = Vector3::new(sx, sy, sz);
        // The partner's glue centre in the world, then in the controller's
        // own frame.
        let shown = Vector3::new(qx, qy, qz)
            + rotate(
                other.orientation,
                centre(&partner.position, partner_points) - partner_pivot,
            );
        let back = rotate(conjugate(own.orientation), shown - Vector3::new(px, py, pz));
        let start_turn = hamilton(conjugate(own.orientation), other.orientation);
        let end = self.centre(points) - own_pivot;
        let ninety = std::f32::consts::FRAC_PI_2;
        let (end_turn, turns) = if points.to_axis() == Axis::Y {
            // The partner comes to the controller's nearest quarter turn.
            let quarter_turns = -(yaw(start_turn) / ninety + 0.5).floor() as i32;
            (about_y(quarter_turns as f32 * ninety), -quarter_turns)
        } else {
            let normal = points.to_offset();
            let partner_normal = partner_points.to_offset();
            let mut angle = (partner_normal.x as f32).atan2(partner_normal.z as f32)
                - (normal.x as f32).atan2(normal.z as f32);
            if points.to_axis() == partner_points.to_axis() {
                angle += std::f32::consts::PI;
            }
            let quarter_turns = -(angle / ninety + 0.5).floor() as i32;
            (about_y(angle), quarter_turns)
        };
        self.lock().drawing = Some(Drawing {
            start_seat: [back.x as f32, back.y as f32, back.z as f32],
            end_seat: [end.x as f32, end.y as f32, end.z as f32],
            start_turn,
            end_turn,
            turns: turns.rem_euclid(4) as u8,
        });
    }

    /// What the physics takes this tick for this glue: the sub-levels it
    /// joins and the constraint between them, by `lerpFactor` and
    /// `rotationLerpFactor`. `None` for a glue that draws nothing.
    pub fn merge_link(&self, world: &World) -> Option<(u32, u32, Merge)> {
        let (drawing, age, partner) = {
            let data = self.lock();
            if !data.controller {
                return None;
            }
            (data.drawing?, data.age, data.partner?)
        };
        let manager = world.lock_sublevels();
        let own = manager.sublevel_at(&self.position)?;
        let partner_level = manager.sublevel_at(&partner)?;
        let partner_pivot = manager.pivot_of(partner_level)?;
        drop(manager);
        let partner_points = facing(world.get_block_state_id(&partner))?;
        let glue = centre(&partner, partner_points) - partner_pivot;
        let time = f64::from(age.min(DURATION)) / f64::from(DURATION);
        let lerp = time.powi(5) as f32;
        let turn_lerp = (lerp * 2.0).min(1.0);
        Some((
            own,
            partner_level,
            Merge {
                controller: own,
                partner: partner_level,
                seat: std::array::from_fn(|axis| {
                    drawing.start_seat[axis]
                        + lerp * (drawing.end_seat[axis] - drawing.start_seat[axis])
                }),
                turn: slerp(drawing.start_turn, drawing.end_turn, turn_lerp),
                glue: [glue.x as f32, glue.y as f32, glue.z as f32],
            },
        ))
    }

    /// `tick`: the controller merges the two sub-levels once its partner
    /// has arrived; a glue that cannot, or has waited too long, lets go.
    fn tick(&self, world: &Arc<World>) {
        let (controller, drawing, partner, age) = {
            let data = self.lock();
            (data.controller, data.drawing, data.partner, data.age)
        };
        if controller && let Some((drawing, partner)) = drawing.zip(partner) {
            if age > DURATION + WAIT_ASSEMBLE {
                world.merge_glued(&self.position, &partner, drawing.turns);
                return;
            }
        } else if age > GIVE_UP || partner.is_none() || (controller && drawing.is_none()) {
            self.break_glue(world, partner);
        }
        self.lock().age = age.saturating_add(1);
    }

    /// `breakGlue`: both glues go, with their drops.
    fn break_glue(&self, world: &Arc<World>, partner: Option<BlockPos>) {
        for position in std::iter::once(self.position).chain(partner) {
            if is_glue(world.get_block_state_id(&position)) {
                world.break_block(&position, None, BlockFlags::NOTIFY_ALL);
            }
        }
    }
}

impl Drop for MergingGlueBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl BlockEntity for MergingGlueBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    /// `write`: what the client draws the glue by, and all the server keeps.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_bool("Controller", data.controller);
        if let Some(partner) = data.partner {
            nbt.put_long("PartnerPosition", partner.as_long());
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let glue = Self::new(position);
        let mut data = glue.lock();
        data.controller = nbt.get_bool("Controller").unwrap_or(false);
        data.partner = nbt.get_long("PartnerPosition").map(BlockPos::from_i64);
        drop(data);
        glue
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `remove`: a glue takes its other end with it, with its drops, unless
    /// a merge is moving them, which breaks both first.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        if let Some(partner) = self.lock().partner
            && is_glue(world.get_block_state_id(&partner))
        {
            world.break_block(&partner, None, BlockFlags::NOTIFY_ALL);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Whether `state` is the merging glue's.
pub(crate) fn is_glue(state: BlockStateId) -> bool {
    Block::from_state_id(state).name == BLOCK
}

/// `getCenter`: the middle of the face the glue is fastened to, the middle
/// of its block half a block back along the way it faces.
fn centre(position: &BlockPos, facing: BlockDirection) -> Vector3<f64> {
    let out = facing.to_offset();
    position.to_centered_f64()
        - Vector3::new(
            f64::from(out.x) * 0.5,
            f64::from(out.y) * 0.5,
            f64::from(out.z) * 0.5,
        )
}

/// `PlaceMergingGluePacket.handle`: two glues appear where the player
/// linked them, each tied to the other, and the first draws the second's
/// sub-level in.
pub fn place(player: &Arc<Player>, data: &[u8]) {
    let Some(placement) = Placement::read(data) else {
        return;
    };
    let world = player.world();
    let parent = placement.parent.offset(placement.parent_facing.to_offset());
    let child = placement.child.offset(placement.child_facing.to_offset());
    if !world.block_within_reach(player, &placement.child, LINK_REACH) {
        return;
    }
    let inventory = player.inventory();
    let glue = inventory.get_stack_in_hand(placement.hand);
    if !mods::item_has_tag(glue.item, GLUE_TAG)
        || world.apart(&placement.parent, &placement.child) > RANGE * RANGE
    {
        return;
    }
    // The glue goes beside the blocks, outside their sub-levels' content:
    // it is their plots that say which sub-level each place belongs to.
    let linked = {
        let manager = world.lock_sublevels();
        manager.sublevel_at(&parent).is_some() && manager.sublevel_at(&child).is_some()
    };
    if !linked {
        return;
    }
    let Some(controller) = add_glue(&world, &parent, &child, placement.parent_facing, true) else {
        return;
    };
    let Some(partner) = add_glue(&world, &child, &parent, placement.child_facing, false) else {
        world.set_block_state(&parent, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
        return;
    };
    let (Some(controller), Some(partner)) = (
        MergingGlueBlockEntity::of(&controller),
        MergingGlueBlockEntity::of(&partner),
    ) else {
        return;
    };
    player.increment_stat(StatisticCategory::Used, glue.item.id as i32, 1);
    controller.start_controlling(&world, partner);
    world.sync_merging_glue(controller);
    world.sync_merging_glue(partner);
}

/// `addMergingGlue`: a glue at `placed`, facing `facing`, tied to the glue
/// at `other`; `None` when the block would not go there.
fn add_glue(
    world: &Arc<World>,
    placed: &BlockPos,
    other: &BlockPos,
    facing: BlockDirection,
    controller: bool,
) -> Option<Arc<dyn BlockEntity>> {
    let block = Block::from_registry_key(BLOCK)?;
    let state = with(
        block,
        block.default_state.id,
        "facing",
        direction_name(facing),
    )?;
    // `setBlockAndUpdate` is refused where no chunk is loaded.
    world.set_block_state(placed, state, BlockFlags::NOTIFY_ALL);
    if world.get_block_state_id(placed) != state {
        return None;
    }
    let entity = world.get_block_entity(placed)?;
    let glue = MergingGlueBlockEntity::of(&entity)?;
    glue.set_controller(controller);
    glue.set_partner(*other);
    Some(entity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glue_keeps_its_controller_and_its_partner_in_nbt() {
        let position = BlockPos::new(10, 64, -7);
        let glue = MergingGlueBlockEntity::new(position);
        glue.set_controller(true);
        glue.set_partner(BlockPos::new(1_280_000, 128, 5));

        let mut nbt = NbtCompound::new();
        glue.write_nbt(&mut nbt);
        assert_eq!(nbt.get_bool("Controller"), Some(true));
        assert_eq!(
            nbt.get_long("PartnerPosition"),
            Some(BlockPos::new(1_280_000, 128, 5).as_long())
        );
        let back = MergingGlueBlockEntity::from_nbt(&nbt, position);
        assert!(back.lock().controller);
        assert_eq!(back.lock().partner, Some(BlockPos::new(1_280_000, 128, 5)));
    }

    #[test]
    fn a_glue_is_fastened_to_the_middle_of_its_face() {
        // Facing north, it hangs on the block south of it: its centre is
        // the face between them. Facing up, on the block below.
        let glue = MergingGlueBlockEntity::new(BlockPos::new(10, 64, -7));
        assert_eq!(
            glue.centre(BlockDirection::North),
            Vector3::new(10.5, 64.5, -6.0)
        );
        assert_eq!(
            glue.centre(BlockDirection::Up),
            Vector3::new(10.5, 64.0, -6.5)
        );
    }
}
