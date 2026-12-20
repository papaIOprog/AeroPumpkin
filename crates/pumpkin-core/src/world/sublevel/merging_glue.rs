//! The merging glues on sub-levels: what the physics is fed every tick
//! while a glue draws its partner in, and the merge itself, which lays one
//! sub-level's plot into the other's, turned to fit.

use std::sync::Arc;

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_sublevel::Merge;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;
use tracing::info;

use super::{SubLevelManager, World, lay::Into};
use crate::block::entities::BlockEntity;
use crate::mods::simulated::directional_axis::facing;
use crate::mods::simulated::merging_glue::{self, MergingGlueBlockEntity};

/// A merge a controller's glue asked for: the lighter sub-level's blocks are
/// laid into the heavier one's plot, turned by `turns` quarter turns about
/// up, the block behind its glue, at `anchor`, going to the heavier one's
/// glue position, `goal`.
#[derive(Debug, Clone, Copy)]
pub struct MergeRequest {
    pub absorbed: u32,
    pub survivor: u32,
    pub anchor: BlockPos,
    pub goal: BlockPos,
    pub turns: u8,
}

impl World {
    /// The merging glue at `position`, if any.
    #[must_use]
    pub fn merging_glue_at(&self, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
        self.get_block_entity(position)
            .filter(|entity| MergingGlueBlockEntity::of(entity).is_some())
    }

    /// `sendData`: tells the clients of what the glue remembers, and keeps
    /// it with the chunk.
    pub fn sync_merging_glue(&self, glue: &MergingGlueBlockEntity) {
        let mut nbt = NbtCompound::new();
        glue.write_nbt(&mut nbt);
        let position = glue.get_position();
        let mut full = nbt.clone();
        full.put_string("id", glue.resource_location().to_owned());
        full.put_int("x", position.0.x);
        full.put_int("y", position.0.y);
        full.put_int("z", position.0.z);
        self.add_block_entity_nbt(position, &full);
        self.tell_block_entity(position, glue.get_id(), &nbt);
    }

    /// The merging glues' constraints for this tick's physics:
    /// `sable$physicsTick` for every glue on a sub-level that draws a
    /// partner.
    pub(super) fn merging_glue_links(&self) -> Vec<Merge> {
        let mut merges = Vec::new();
        if !merging_glue::any_loaded() || self.lock_sublevels().is_empty() {
            return merges;
        }
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                let Some(glue) = MergingGlueBlockEntity::of(entity) else {
                    continue;
                };
                if !SubLevelManager::is_plot_chunk(entity.get_position().chunk_position()) {
                    continue;
                }
                if let Some((_, _, merge)) = glue.merge_link(self) {
                    merges.push(merge);
                }
            }
        }
        merges
    }

    /// `MergingGlueBlockEntity.tick`, once the partner has arrived: the
    /// lighter of the two sub-levels is laid into the heavier one, with the
    /// turn its own glue worked out, the other way round for the partner's,
    /// and both glues go. A sub-level of unknown mass counts as the lighter.
    pub fn merge_glued(self: &Arc<Self>, controller: &BlockPos, partner: &BlockPos, turns: u8) {
        let (points, partner_points) = (
            facing(self.get_block_state_id(controller)),
            facing(self.get_block_state_id(partner)),
        );
        let Some((points, partner_points)) = points.zip(partner_points) else {
            return;
        };
        let request = {
            let manager = self.lock_sublevels();
            let (Some(own), Some(other)) = (
                manager.sublevel_at(controller),
                manager.sublevel_at(partner),
            ) else {
                return;
            };
            let partner_lighter = matches!(
                (manager.mass_of(own), manager.mass_of(other)),
                (Some(own_mass), Some(other_mass)) if other_mass < own_mass
            );
            if partner_lighter {
                MergeRequest {
                    absorbed: other,
                    survivor: own,
                    anchor: partner.offset(partner_points.opposite().to_offset()),
                    goal: *controller,
                    turns: (4 - turns) % 4,
                }
            } else {
                MergeRequest {
                    absorbed: own,
                    survivor: other,
                    anchor: controller.offset(points.opposite().to_offset()),
                    goal: *partner,
                    turns,
                }
            }
        };
        for position in [*controller, *partner] {
            if merging_glue::is_glue(self.get_block_state_id(&position)) {
                self.break_block(&position, None, BlockFlags::NOTIFY_ALL);
            }
        }
        self.lock_sublevels().note_merge(request);
    }

    /// Simulated's `disassembleSubLevel` from one sub-level into another,
    /// for a merge: the absorbed sub-level's plot is laid into the
    /// survivor's, and both are one.
    pub(super) async fn merge_plot(self: Arc<Self>, request: MergeRequest) {
        let MergeRequest {
            absorbed,
            survivor,
            anchor,
            goal,
            turns,
        } = request;
        self.lay_plot(absorbed, Into::SubLevel(survivor), anchor, goal, turns)
            .await;
        info!("sublevel {absorbed} merged into sublevel {survivor}");
    }
}

impl SubLevelManager {
    /// The mass of sub-level `id`'s content, as its body carries it.
    #[must_use]
    pub fn mass_of(&self, id: u32) -> Option<f32> {
        self.physics.mass_of(id)
    }

    /// Notes a merge for the next tick to lay out.
    pub(crate) fn note_merge(&mut self, request: MergeRequest) {
        self.merges.push(request);
    }

    /// The merges noted since the last call.
    pub(crate) fn take_merges(&mut self) -> Vec<MergeRequest> {
        std::mem::take(&mut self.merges)
    }
}
