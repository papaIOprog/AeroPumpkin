use pumpkin_data::{
    Block,
    block_properties::{Axis, OakLogLikeProperties},
};
use pumpkin_util::{
    math::{position::BlockPos, vector3::Vector3},
    random::{RandomGenerator, RandomImpl},
};

use super::TrunkPlacer;
use crate::generation::proto_chunk::GenerationCache;
use crate::{
    generation::{
        block_state_provider::BlockStateProvider,
        feature::features::tree::{TreeFeature, TreeNode},
    },
    world::WorldPortalExt,
};

pub struct FancyTrunkPlacer;

impl FancyTrunkPlacer {
    #[expect(clippy::too_many_arguments)]
    pub fn generate<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        _placer: &TrunkPlacer,
        height: u32,
        start_pos: BlockPos,
        chunk: &mut T,
        random: &mut RandomGenerator,
        below_trunk_provider: &BlockStateProvider,
        trunk_provider: &BlockStateProvider,
        force_dirt: bool,
    ) -> (Vec<TreeNode>, Vec<BlockPos>) {
        let j = height as i32 + 2;
        let k = ((j as f64) * 0.618).floor() as i32;

        TrunkPlacer::set_dirt(
            block_registry,
            chunk,
            random,
            &start_pos.down(),
            below_trunk_provider,
            force_dirt,
        );

        let l = ((1.382 + (1.0 * (j as f64) / 13.0).powf(2.0)).floor() as i32).min(1);
        let m = start_pos.0.y + k;
        let top_branch_y = j - 5;
        let mut list: Vec<BranchPosition> = Vec::new();
        let mut logs = Vec::new();

        // Vanilla `FancyTrunkPlacer.placeTrunk`: initial top cluster is at `j - 5`, not `k`.
        list.push(BranchPosition::new(start_pos.up_height(top_branch_y), m));

        for n in (0..=top_branch_y).rev() {
            let f = Self::should_generate_branch(j, n);
            if f < 0.0f32 {
                continue;
            }

            for _o in 0..l {
                let g = f64::from(f) * (f64::from(random.next_f32()) + 0.328f64);
                let h = f64::from(random.next_f32() * 2.0f32) * std::f64::consts::PI;
                let p = g * h.sin() + 0.5f64;
                let q = g * h.cos() + 0.5f64;

                let block_pos = start_pos.add(p.floor() as i32, n - 1, q.floor() as i32);
                let block_pos_2 = block_pos.up_height(5);

                let (ok, new_logs) = Self::make_or_check_branch(
                    block_registry,
                    chunk,
                    random,
                    block_pos.0,
                    block_pos_2.0,
                    trunk_provider,
                    false,
                );
                logs.extend_from_slice(&new_logs);

                if !ok {
                    continue;
                }

                let r = start_pos.0.x - block_pos.0.x;
                let s = start_pos.0.z - block_pos.0.z;
                let t = (block_pos.0.y as f64) - ((r * r + s * s) as f64).sqrt() * 0.381f64;
                let u = if t > (m as f64) { m } else { t as i32 };

                let block_pos_3 = BlockPos::new(start_pos.0.x, u, start_pos.0.z);

                let (ok, new_logs) = Self::make_or_check_branch(
                    block_registry,
                    chunk,
                    random,
                    block_pos_3.0,
                    block_pos.0,
                    trunk_provider,
                    false,
                );
                logs.extend_from_slice(&new_logs);

                if !ok {
                    continue;
                }
                list.push(BranchPosition::new(block_pos, block_pos_3.0.y));
            }
        }

        let (_, new_logs) = Self::make_or_check_branch(
            block_registry,
            chunk,
            random,
            start_pos.0,
            start_pos.up_height(k).0,
            trunk_provider,
            true,
        );
        logs.extend_from_slice(&new_logs);
        Self::make_branches(
            block_registry,
            chunk,
            random,
            j,
            start_pos.0,
            trunk_provider,
            &list,
            &mut logs,
        );

        let mut list_2: Vec<TreeNode> = Vec::new();
        for branch_position in list {
            if Self::is_high_enough(j, branch_position.get_end_y() - start_pos.0.y) {
                list_2.push(branch_position.node);
            }
        }
        (list_2, logs)
    }

    fn make_or_check_branch<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        start_pos: Vector3<i32>,
        branch_pos: Vector3<i32>,
        trunk_provider: &BlockStateProvider,
        make: bool,
    ) -> (bool, Vec<BlockPos>) {
        if !make && start_pos == branch_pos {
            return (true, vec![]);
        }

        let block_pos_offset = Vector3::new(
            branch_pos.x - start_pos.x,
            branch_pos.y - start_pos.y,
            branch_pos.z - start_pos.z,
        );
        let i = Self::get_longest_side(block_pos_offset);

        let f = block_pos_offset.x as f32 / i as f32;
        let g = block_pos_offset.y as f32 / i as f32;
        let h = block_pos_offset.z as f32 / i as f32;

        let mut logs = Vec::new();
        for j in 0..=i {
            let block_pos_2 = BlockPos(start_pos.add_raw(
                (0.5f32 + j as f32 * f).floor() as i32,
                (0.5f32 + j as f32 * g).floor() as i32,
                (0.5f32 + j as f32 * h).floor() as i32,
            ));

            if make {
                let axis = Self::get_log_axis(start_pos, block_pos_2.0);
                if TrunkPlacer::place_with(
                    block_registry,
                    chunk,
                    random,
                    &block_pos_2,
                    trunk_provider,
                    |state| {
                        let block = Block::from_state_id(state.id);
                        let mut props = OakLogLikeProperties::from_state_id(state.id);
                        props.axis = axis;
                        props.to_state_id(block).to_state()
                    },
                ) {
                    logs.push(block_pos_2);
                }
            } else {
                let block = GenerationCache::get_block_state(chunk, &block_pos_2.0);
                if !TreeFeature::can_replace_or_log(block.to_state(), block.to_block_id()) {
                    return (false, logs);
                }
            }
        }
        (true, logs)
    }

    #[expect(clippy::too_many_arguments)]
    fn make_branches<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        tree_height: i32,
        start_pos: Vector3<i32>,
        trunk_provider: &BlockStateProvider,
        branch_positions: &[BranchPosition],
        logs: &mut Vec<BlockPos>,
    ) {
        for branch_position in branch_positions {
            let i = branch_position.get_end_y();
            let block_pos = BlockPos::new(start_pos.x, i, start_pos.z);
            if block_pos == branch_position.node.center
                || !Self::is_high_enough(tree_height, i - start_pos.y)
            {
                continue;
            }
            let (_, new_logs) = Self::make_or_check_branch(
                block_registry,
                chunk,
                random,
                block_pos.0,
                branch_position.node.center.0,
                trunk_provider,
                true,
            );
            logs.extend_from_slice(&new_logs);
        }
    }

    fn should_generate_branch(tree_height: i32, height: i32) -> f32 {
        if (height as f32) < (tree_height as f32) * 0.3f32 {
            return -1.0f32;
        }
        let f = (tree_height as f32) / 2.0f32;
        let g = f - (height as f32);
        let mut h = (f * f - g * g).sqrt();
        if g == 0.0f32 {
            h = f;
        } else if g.abs() >= f {
            return 0.0f32;
        }
        h * 0.5f32
    }

    fn get_longest_side(offset: Vector3<i32>) -> i32 {
        let x = offset.x.abs();
        let y = offset.y.abs();
        let z = offset.z.abs();
        x.max(y.max(z))
    }

    fn get_log_axis(branch_start: Vector3<i32>, branch_end: Vector3<i32>) -> Axis {
        let x = (branch_end.x - branch_start.x).abs();
        let z = (branch_end.z - branch_start.z).abs();
        let max = x.max(z);
        if max > 0 {
            if x == max { Axis::X } else { Axis::Z }
        } else {
            Axis::Y
        }
    }

    fn is_high_enough(tree_height: i32, height: i32) -> bool {
        (height as f64) >= (tree_height as f64) * 0.2
    }
}

pub struct BranchPosition {
    pub node: TreeNode,
    end_y: i32,
}

impl BranchPosition {
    #[must_use]
    pub const fn new(pos: BlockPos, end_y: i32) -> Self {
        Self {
            node: TreeNode {
                center: pos,
                foliage_radius: 0,
                giant_trunk: false,
            },
            end_y,
        }
    }

    #[must_use]
    pub const fn get_end_y(&self) -> i32 {
        self.end_y
    }
}

#[cfg(test)]
mod tests {
    use super::FancyTrunkPlacer;

    #[test]
    fn branch_radius_at_zero_is_halved() {
        // height = 10 -> f = 5.0, y = 5 -> g = 0.0, vanilla returns f * 0.5 = 2.5 (not 5.0).
        let radius = FancyTrunkPlacer::should_generate_branch(10, 5);
        assert!((radius - 2.5).abs() < 1e-6, "got {radius}");
    }
}
