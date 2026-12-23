use pumpkin_util::{math::position::BlockPos, random::RandomGenerator};

use super::{FoliagePlacer, LeaveValidator};
use crate::generation::block_state_provider::BlockStateProvider;
use crate::generation::feature::features::tree::TreeNode;
use crate::generation::proto_chunk::GenerationCache;
use crate::world::WorldPortalExt;

pub struct AcaciaFoliagePlacer;

impl AcaciaFoliagePlacer {
    #[expect(clippy::too_many_arguments)]
    pub fn generate<T: GenerationCache>(
        &self,
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        node: &TreeNode,
        foliage_height: i32,
        radius: i32,
        offset: i32,
        foliage_provider: &BlockStateProvider,
    ) -> Vec<BlockPos> {
        let mut foliage_positions = Vec::new();
        let pos = node.center.up_height(offset);
        FoliagePlacer::generate_square(
            &mut foliage_positions,
            self,
            block_registry,
            chunk,
            random,
            pos,
            radius + node.foliage_radius,
            -1 - foliage_height,
            node.giant_trunk,
            foliage_provider,
        );
        FoliagePlacer::generate_square(
            &mut foliage_positions,
            self,
            block_registry,
            chunk,
            random,
            pos,
            radius - 1,
            -foliage_height,
            node.giant_trunk,
            foliage_provider,
        );
        FoliagePlacer::generate_square(
            &mut foliage_positions,
            self,
            block_registry,
            chunk,
            random,
            pos,
            radius + node.foliage_radius - 1,
            0,
            node.giant_trunk,
            foliage_provider,
        );
        foliage_positions
    }

    #[must_use]
    pub const fn get_random_height() -> i32 {
        0
    }
}

impl LeaveValidator for AcaciaFoliagePlacer {
    fn is_invalid_for_leaves(
        &self,
        _random: &mut pumpkin_util::random::RandomGenerator,
        dx: i32,
        y: i32,
        dz: i32,
        radius: i32,
        _giant_trunk: bool,
    ) -> bool {
        if y == 0 {
            return (dx > 1 || dz > 1) && dx != 0 && dz != 0;
        }
        dx == radius && dz == radius && radius > 0
    }
}
