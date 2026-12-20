//! The merging glues on sub-levels: what the physics is fed every tick
//! while a glue draws its partner in, and the merge itself, which lays one
//! sub-level's plot into the other's, turned to fit.

use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::{Block, BlockState};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_sublevel::Merge;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use tracing::{info, warn};

use super::{SubLevelManager, Turn, World, placed, placed_state};
use crate::block::entities::BlockEntity;
use crate::mods::glue::GlueEntity;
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

    /// Simulated's `disassembleSubLevel` from one sub-level into another:
    /// the blocks parked for `absorbed` are laid into `survivor`'s plot
    /// where the merge puts them, the entities parked with them move the
    /// same way, and the absorbed one goes.
    pub(super) async fn merge_plot(self: Arc<Self>, request: MergeRequest) {
        let MergeRequest {
            absorbed,
            survivor,
            anchor,
            goal,
            turns,
        } = request;
        let (bounds, held) = {
            let manager = self.lock_sublevels();
            let Some(bounds) = manager.bounds_of(absorbed) else {
                return;
            };
            let mut held = manager.chunks_of(survivor).unwrap_or_default();
            held.extend(manager.chunks_of(absorbed).unwrap_or_default());
            (bounds, held)
        };
        if !self.await_chunks(&held).await {
            warn!("sublevel {absorbed}: its plot chunks never loaded; not merged into {survivor}");
            return;
        }
        let turn = Turn {
            axis: Axis::Y,
            turns,
        };
        // The absorbed sub-level's balloon gas goes with its blocks.
        let (gas, from_grid, to_grid) = {
            let manager = self.lock_sublevels();
            let (Some(from), Some(to)) = (manager.anchor_of(absorbed), manager.anchor_of(survivor))
            else {
                return;
            };
            (
                manager.physics.seeds(absorbed),
                from.floor_to_i32(),
                to.floor_to_i32(),
            )
        };
        let copy = BlockFlags::SKIP_BLOCK_ADDED_CALLBACK | BlockFlags::UPDATE_KNOWN_SHAPE;
        for x in bounds[0]..=bounds[3] {
            for y in bounds[1]..=bounds[4] {
                for z in bounds[2]..=bounds[5] {
                    let parked = BlockPos::new(x, y, z);
                    let state = self.get_block_state_id(&parked);
                    if state == Block::AIR.default_state.id {
                        continue;
                    }
                    let landed = laid(&parked, &anchor, &goal, turn);
                    let state = BlockState::from_id(state);
                    let state = placed_state(Block::from_state_id(state.id), state, turn);
                    self.set_block_state(&landed, state, copy);
                    if let Some(block_entity) = self.get_block_entity(&parked) {
                        self.restore_block_entity_at(&block_entity, landed);
                    }
                }
            }
        }
        self.move_parked(bounds, anchor, goal, turn);
        let clear = BlockFlags::NOTIFY_ALL
            | BlockFlags::SKIP_DROPS
            | BlockFlags::FORCE_STATE
            | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK;
        for x in bounds[0]..=bounds[3] {
            for y in bounds[1]..=bounds[4] {
                for z in bounds[2]..=bounds[5] {
                    self.set_block_state(
                        &BlockPos::new(x, y, z),
                        Block::AIR.default_state.id,
                        clear,
                    );
                }
            }
        }
        if self.remove_sublevel(absorbed) {
            info!("sublevel {absorbed} merged into sublevel {survivor}");
        }
        self.rescan_sublevel(survivor);
        let gas: Vec<([i32; 3], f32)> = gas
            .into_iter()
            .map(|(cell, fill)| {
                let parked = BlockPos::new(
                    from_grid.x + cell[0],
                    from_grid.y + cell[1],
                    from_grid.z + cell[2],
                );
                let landed = laid(&parked, &anchor, &goal, turn);
                (
                    [
                        landed.0.x - to_grid.x,
                        landed.0.y - to_grid.y,
                        landed.0.z - to_grid.z,
                    ],
                    fill,
                )
            })
            .collect();
        self.lock_sublevels().physics.seed_gas(survivor, &gas);
    }

    /// Moves the entities and the glue parked in a sub-level's `bounds`
    /// the way a merge lays its blocks: by `turn` about `anchor`, to `goal`.
    fn move_parked(
        self: &Arc<Self>,
        bounds: [i32; 6],
        anchor: BlockPos,
        goal: BlockPos,
        turn: Turn,
    ) {
        let from = anchor.to_centered_f64();
        let to = goal.to_centered_f64();
        let low = [
            f64::from(bounds[0]),
            f64::from(bounds[1]),
            f64::from(bounds[2]),
        ];
        let high = [
            f64::from(bounds[3]) + 1.0,
            f64::from(bounds[4]) + 1.0,
            f64::from(bounds[5]) + 1.0,
        ];
        for entity in self.entities.load().iter() {
            if let Some(glue) = entity.cast_any().downcast_ref::<GlueEntity>() {
                let [min_x, min_y, min_z, max_x, max_y, max_z] = glue.bounds();
                let outside = |axis: usize| {
                    [max_x, max_y, max_z][axis] <= low[axis]
                        || [min_x, min_y, min_z][axis] >= high[axis]
                };
                if (0..3).any(outside) {
                    continue;
                }
                let lands = |corner: Vector3<f64>| to + turned(corner - from, turn);
                let first = lands(Vector3::new(min_x, min_y, min_z));
                let second = lands(Vector3::new(max_x, max_y, max_z));
                let kind = glue.kind();
                glue.remove();
                GlueEntity::spawn(
                    self,
                    kind,
                    [
                        first.x.min(second.x),
                        first.y.min(second.y),
                        first.z.min(second.z),
                        first.x.max(second.x),
                        first.y.max(second.y),
                        first.z.max(second.z),
                    ],
                );
                continue;
            }
            let entity = entity.get_entity();
            let pos = entity.pos.load();
            let block = pos.floor_to_i32();
            if block.x < bounds[0]
                || block.x > bounds[3]
                || block.y < bounds[1]
                || block.y > bounds[4]
                || block.z < bounds[2]
                || block.z > bounds[5]
            {
                continue;
            }
            entity.set_pos(to + turned(pos - from, turn));
        }
    }
}

/// `offset` turned by `turn`.
fn turned(offset: Vector3<f64>, turn: Turn) -> Vector3<f64> {
    let place = placed([offset.x, offset.y, offset.z], turn);
    Vector3::new(place[0], place[1], place[2])
}

/// Where the block `parked` lands, `anchor`'s block going to `goal`'s: the
/// merge's `AssemblyTransform.apply`, block centres to block centres.
fn laid(parked: &BlockPos, anchor: &BlockPos, goal: &BlockPos, turn: Turn) -> BlockPos {
    let offset = turned(parked.0.sub(&anchor.0).to_f64(), turn);
    BlockPos::new(
        goal.0.x + offset.x.round() as i32,
        goal.0.y + offset.y.round() as i32,
        goal.0.z + offset.z.round() as i32,
    )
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
