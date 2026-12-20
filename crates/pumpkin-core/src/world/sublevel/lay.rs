//! Laying one sub-level's plot into another's, or into the world: what
//! Simulated's `disassembleSubLevel` from one sub-level to another does,
//! as the merging glue and the swivel bearing call it.

use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::{Block, BlockState};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use tracing::warn;

use super::{Turn, World, placed, placed_state, region_chunks};
use crate::mods::glue::GlueEntity;

/// Where a laid plot goes: into sub-level `Some(id)`'s plot, or into the
/// world.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Into {
    SubLevel(u32),
    World,
}

impl World {
    /// Simulated's `disassembleSubLevel` between sub-levels: the blocks
    /// parked for `from` are laid where the transform puts them, its block
    /// `anchor` going to `goal`, turned by `turns` quarter turns about up;
    /// the entities and glue parked with them move the same way, and the
    /// sub-level goes. Its balloon gas follows its blocks into `into`.
    pub(super) async fn lay_plot(
        self: Arc<Self>,
        from: u32,
        into: Into,
        anchor: BlockPos,
        goal: BlockPos,
        turns: u8,
    ) {
        let turn = Turn {
            axis: Axis::Y,
            turns,
        };
        let landed_bounds = |corner: [i32; 3]| {
            laid(
                &BlockPos::new(corner[0], corner[1], corner[2]),
                &anchor,
                &goal,
                turn,
            )
            .0
        };
        let (bounds, held) = {
            let manager = self.lock_sublevels();
            let Some(bounds) = manager.bounds_of(from) else {
                return;
            };
            let mut held = manager.chunks_of(from).unwrap_or_default();
            match into {
                Into::SubLevel(id) => held.extend(manager.chunks_of(id).unwrap_or_default()),
                // The destination's chunks, for the copy to write into.
                Into::World => held.extend(region_chunks(
                    landed_bounds([bounds[0], bounds[1], bounds[2]]),
                    landed_bounds([bounds[3], bounds[4], bounds[5]]),
                )),
            }
            (bounds, held)
        };
        if !self.await_chunks(&held).await {
            warn!("sublevel {from}: its plot chunks never loaded; its blocks stay put");
            return;
        }
        let gas = {
            let manager = self.lock_sublevels();
            let Some(from_anchor) = manager.anchor_of(from) else {
                return;
            };
            let to_grid = match into {
                Into::SubLevel(id) => manager.anchor_of(id).map(|anchor| anchor.floor_to_i32()),
                Into::World => None,
            };
            (
                manager.physics.seeds(from),
                from_anchor.floor_to_i32(),
                to_grid,
            )
        };
        self.copy_laid_blocks(bounds, anchor, goal, turn);
        self.move_parked(bounds, anchor, goal, turn);
        self.clear_parked(bounds);
        self.remove_sublevel(from);
        let (seeds, from_grid, to_grid) = gas;
        match into {
            Into::SubLevel(id) => {
                let gas = to_grid
                    .map(|to_grid| relaid_gas(seeds, from_grid, to_grid, anchor, goal, turn))
                    .unwrap_or_default();
                self.rescan_sublevel(id);
                self.lock_sublevels().physics.seed_gas(id, &gas);
            }
            Into::World => {
                // The destination chunks were only held for the copy. Into
                // the world the gas is let go: the world's balloons fill from
                // their heaters again.
                self.let_chunks_go(&region_chunks(
                    landed_bounds([bounds[0], bounds[1], bounds[2]]),
                    landed_bounds([bounds[3], bounds[4], bounds[5]]),
                ));
            }
        }
    }

    /// Copies the blocks parked in a sub-level's `bounds` to where they
    /// land, their block entities with them.
    fn copy_laid_blocks(
        self: &Arc<Self>,
        bounds: [i32; 6],
        anchor: BlockPos,
        goal: BlockPos,
        turn: Turn,
    ) {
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
    }

    /// Clears the blocks parked in a sub-level's `bounds`, without drops or
    /// what a replaced block entity would do.
    fn clear_parked(self: &Arc<Self>, bounds: [i32; 6]) {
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
    }

    /// Moves the entities and the glue parked in a sub-level's `bounds`
    /// the way its blocks are laid: by `turn` about `anchor`, to `goal`.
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
/// `AssemblyTransform.apply`, block centres to block centres.
fn laid(parked: &BlockPos, anchor: &BlockPos, goal: &BlockPos, turn: Turn) -> BlockPos {
    let offset = turned(parked.0.sub(&anchor.0).to_f64(), turn);
    BlockPos::new(
        goal.0.x + offset.x.round() as i32,
        goal.0.y + offset.y.round() as i32,
        goal.0.z + offset.z.round() as i32,
    )
}

/// The gas seeds of a laid plot, counted from the anchor block of the
/// sub-level they landed in.
fn relaid_gas(
    seeds: Vec<([i32; 3], f32)>,
    from_grid: Vector3<i32>,
    to_grid: Vector3<i32>,
    anchor: BlockPos,
    goal: BlockPos,
    turn: Turn,
) -> Vec<([i32; 3], f32)> {
    seeds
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
        .collect()
}
