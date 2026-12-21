//! The ropes at work, as Simulated runs them: what the physics is fed
//! every tick, what comes back to the holders, the clients' sync, and how
//! a strand finds its holders again once either has moved.

use std::sync::Arc;

use pumpkin_sublevel::{RopeEnd, RopeStrand};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use super::spring::area_loaded;
use super::{SubLevelManager, World, find_player, send_mod_payload};
use crate::block::entities::BlockEntity;
use crate::entity::player::Player;
use crate::mods::simulated::rope::{
    self, Holder, ROPE_DATA, ROPE_STOPPED, RopeAttachment, RopeAttachmentPoint,
};

/// `ServerLevelRopeManager`: the world's strands, by the block their owner
/// stands at.
#[derive(Default)]
pub struct RopeManager {
    owners: FxHashMap<Uuid, BlockPos>,
}

impl RopeManager {
    /// `addStrand`.
    pub fn add(&mut self, id: Uuid, owner: BlockPos) {
        self.owners.insert(id, owner);
    }

    /// `removeStrand`; nothing without an id.
    pub fn remove(&mut self, id: Option<Uuid>) {
        if let Some(id) = id {
            self.owners.remove(&id);
        }
    }

    /// `getStrand`'s owner.
    #[must_use]
    pub fn owner(&self, id: Uuid) -> Option<BlockPos> {
        self.owners.get(&id).copied()
    }

    fn entries(&self) -> Vec<(Uuid, BlockPos)> {
        self.owners
            .iter()
            .map(|(id, owner)| (*id, *owner))
            .collect()
    }
}

/// The ropes of one tick: the strands the physics took, and the holders
/// that keep them.
#[derive(Default)]
pub(super) struct Ropes {
    pub strands: Vec<RopeStrand>,
    fed: Vec<(Holder, Uuid)>,
}

/// What becomes of a strand whose holder is not there to be worked.
enum Gone {
    /// Its owner is gone: the manager forgets it.
    Drop(Uuid),
    /// Its end's holder is gone: the rope goes, the coupling dropped here.
    Break(Holder, Vector3<f64>),
}

impl World {
    /// `ServerLevelRopeManager.addStrand`: the owner at `owner` keeps the
    /// strand `id`.
    pub fn rope_strand_added(&self, id: Uuid, owner: BlockPos) {
        self.ropes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .add(id, owner);
    }

    /// `removeStrand`.
    pub fn rope_strand_removed(&self, id: Option<Uuid>) {
        self.ropes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
    }

    /// The block the owner of the strand `id` stands at, if any.
    #[must_use]
    pub fn rope_owner(&self, id: Uuid) -> Option<BlockPos> {
        self.ropes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner(id)
    }

    /// `Sable.HELPER.projectOutOfSubLevel`: where a point of a sub-level's
    /// plot, or of the world, stands in the world.
    #[must_use]
    pub fn shown_in_world(&self, at: Vector3<f64>) -> Vector3<f64> {
        self.lock_sublevels().parked_to_world(at).unwrap_or(at)
    }

    /// The ropes the physics takes this tick: `ServerLevelRopeManager
    /// .physicsTick` over every strand whose holders are there to be worked,
    /// after each owner's `destroyRopeIfAttachmentBroken`.
    pub(super) fn rope_strands(self: &Arc<Self>) -> Ropes {
        let mut ropes = Ropes::default();
        if !rope::any_loaded() {
            return ropes;
        }
        let mut gone = Vec::new();
        {
            let manager = self.lock_sublevels();
            let entries = self
                .ropes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entries();
            for (id, owner) in entries {
                let Some(holder) = Holder::at(self, &owner) else {
                    // An unloaded owner keeps its strand: its tick brings
                    // the strand back when its chunk loads.
                    if self.level.is_chunk_loaded(&owner.chunk_position()) {
                        gone.push(Gone::Drop(id));
                    }
                    continue;
                };
                let strand = holder
                    .holder()
                    .strand()
                    .filter(|strand| strand.id == id && holder.holder().owns_rope());
                let Some(strand) = strand else {
                    gone.push(Gone::Drop(id));
                    continue;
                };
                // `destroyRopeIfAttachmentBroken`: an end whose holder is
                // gone, where its chunk is there to know, takes the rope.
                let end = &strand.end.block;
                if !area_loaded(&manager, &self.level, end) {
                    continue;
                }
                let Some(target) = Holder::at(self, end) else {
                    gone.push(Gone::Break(holder, end.to_centered_f64()));
                    continue;
                };
                let Some(start) = Holder::at(self, &strand.start.block) else {
                    continue;
                };
                let (Some(first), Some(last)) = (
                    rope_end(&manager, &strand.start, start.attachment_point(self)),
                    rope_end(&manager, &strand.end, target.attachment_point(self)),
                ) else {
                    continue;
                };
                ropes.strands.push(RopeStrand {
                    id: id.as_u128(),
                    points: strand
                        .points
                        .iter()
                        .map(|point| [point[0] as f32, point[1] as f32, point[2] as f32])
                        .collect(),
                    start: first,
                    end: last,
                    first_segment: strand.extension_goal as f32,
                });
                ropes.fed.push((holder, id));
            }
        }
        for entry in gone {
            match entry {
                Gone::Drop(id) => self.rope_strand_removed(Some(id)),
                Gone::Break(holder, drop) => {
                    let drops = rope::tile_drops(self);
                    rope::destroy_rope(self, &holder, None, Some(drop), drops);
                }
            }
        }
        ropes
    }

    /// `ServerRopeTrackingSystem.sendTrackingData`, after the step: the
    /// points come back to their holders, and the players who track the
    /// owner's chunk hear of them, or once that they stopped moving.
    pub(super) fn ropes_stepped(self: &Arc<Self>, ropes: &Ropes) {
        if ropes.fed.is_empty() {
            return;
        }
        let players: Vec<Arc<Player>> = self.players.load().to_vec();
        let mut sends: Vec<(Uuid, Vec<u8>, &'static str)> = Vec::new();
        {
            let manager = self.lock_sublevels();
            let tick = manager.tick;
            for (holder, id) in &ropes.fed {
                let Some(mut strand) = holder.holder().strand() else {
                    continue;
                };
                strand.points = manager
                    .physics
                    .rope_points(id.as_u128())
                    .iter()
                    .map(|point| {
                        [
                            f64::from(point[0]),
                            f64::from(point[1]),
                            f64::from(point[2]),
                        ]
                    })
                    .collect();
                let watching = Self::rope_watchers(&manager, &players, &holder.position());
                if strand.needs_sync() {
                    strand.stopped = false;
                    strand.just_synced();
                    let packet = rope::rope_data(tick, &holder.position(), &strand);
                    for player in &watching {
                        sends.push((player.gameprofile.id, packet.clone(), ROPE_DATA));
                    }
                } else {
                    // `tickStrandTrackingPlayers`: whoever came to track
                    // the chunk hears the rope as it stands.
                    let mut data = None;
                    for player in &watching {
                        if !strand.tracking.contains(&player.gameprofile.id) {
                            let packet = data.get_or_insert_with(|| {
                                rope::rope_data(tick, &holder.position(), &strand)
                            });
                            sends.push((player.gameprofile.id, packet.clone(), ROPE_DATA));
                        }
                    }
                    if !strand.stopped {
                        strand.stopped = true;
                        let packet = rope::rope_stopped(&holder.position()).to_vec();
                        for player in &watching {
                            sends.push((player.gameprofile.id, packet.clone(), ROPE_STOPPED));
                        }
                    }
                }
                strand.tracking = watching
                    .iter()
                    .map(|player| player.gameprofile.id)
                    .collect();
                holder.holder().set_strand(Some(strand));
            }
        }
        for (uuid, data, channel) in sends {
            if let Some(player) = find_player(&players, uuid) {
                send_mod_payload(player, channel, &data);
            }
        }
    }

    /// `getStrandTrackingPlayers`: the players who track the chunk the
    /// holder at `owner` stands in, which for a parked holder is whoever
    /// tracks its sub-level.
    fn rope_watchers(
        manager: &SubLevelManager,
        players: &[Arc<Player>],
        owner: &BlockPos,
    ) -> Vec<Arc<Player>> {
        if let Some(id) = manager.containing(owner) {
            let tracking = manager.tracking_players(id);
            return players
                .iter()
                .filter(|player| tracking.contains(&player.gameprofile.id))
                .cloned()
                .collect();
        }
        let chunk = owner.chunk_position();
        players
            .iter()
            .filter(|player| {
                player
                    .watched_section
                    .load()
                    .is_within_distance(chunk.x, chunk.y)
            })
            .cloned()
            .collect()
    }

    /// `RopeHolderBlock.afterMove`: the holder that came to `position` says
    /// so in its strand, which finds its attachments again by it, and the
    /// players hear of the rope anew.
    pub(super) fn rope_moved(&self, entity: &Arc<dyn BlockEntity>, position: &BlockPos) {
        let Some(holder) = Holder::of(entity) else {
            return;
        };
        let Some((owner, mut strand)) = owned_or_attached(self, &holder) else {
            return;
        };
        let point = if holder.holder().owns_rope() {
            RopeAttachmentPoint::Start
        } else {
            RopeAttachmentPoint::End
        };
        // The holder may be arriving in a plot whose sub-level is still
        // being copied in: the plot names it before its bounds do.
        let attachment = RopeAttachment {
            point,
            sub_level: self.lock_sublevels().uuid_in_plot(position),
            block: *position,
        };
        match point {
            RopeAttachmentPoint::Start => strand.start = attachment,
            RopeAttachmentPoint::End => strand.end = attachment,
        }
        strand.tracking.clear();
        strand.networked.clear();
        owner.holder().set_strand(Some(strand));
    }
}

/// The owner of the rope `holder` has a hand in, and the strand: its own,
/// or the one it is attached to.
fn owned_or_attached(world: &World, holder: &Holder) -> Option<(Holder, rope::Strand)> {
    if holder.holder().owns_rope() {
        return holder
            .holder()
            .strand()
            .map(|strand| (holder.clone(), strand));
    }
    rope::attached_strand(world, holder.holder())
}

/// `applyAttachment`: where an end is held, in the craft's own frame or
/// the world's; `None` while the craft it names is not there. `local` is
/// the holder's attachment point in its own level.
fn rope_end(
    manager: &SubLevelManager,
    attachment: &RopeAttachment,
    local: Vector3<f64>,
) -> Option<RopeEnd> {
    let Some(uuid) = attachment.sub_level else {
        return Some(RopeEnd {
            sub_level: None,
            anchor: [local.x as f32, local.y as f32, local.z as f32],
        });
    };
    let id = manager.id_of(uuid).filter(|&id| manager.has(id))?;
    let pivot = manager.pivot_of(id)?;
    Some(RopeEnd {
        sub_level: Some(id),
        anchor: [
            (local.x - pivot.x) as f32,
            (local.y - pivot.y) as f32,
            (local.z - pivot.z) as f32,
        ],
    })
}
