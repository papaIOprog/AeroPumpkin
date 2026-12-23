use pumpkin_util::{math::position::BlockPos, random::RandomGenerator};

use super::huge_mushroom::{
    HugeMushroomConfiguration, is_valid_position, mushroom_tree_height, place_mushroom_block,
    place_trunk, with_sides,
};
use crate::generation::proto_chunk::GenerationCache;
use crate::world::WorldPortalExt;

/// Vanilla `HugeRedMushroomFeature`.
pub struct HugeRedMushroomFeature {
    pub config: HugeMushroomConfiguration,
}

impl HugeRedMushroomFeature {
    #[allow(clippy::too_many_arguments)]
    pub fn generate<T: GenerationCache>(
        &self,
        chunk: &mut T,
        block_registry: &dyn WorldPortalExt,
        min_y: i8,
        height: u16,
        _feature: pumpkin_data::placed_feature::PlacedFeature,
        random: &mut RandomGenerator,
        pos: BlockPos,
    ) -> bool {
        let tree_height = mushroom_tree_height(random);
        // Vanilla calls `getTreeRadiusForHeight(-1, -1, radius, y)`, and the red mushroom's
        // formula tests `y < x` with that `x` of -1, so only the trunk column has to be free.
        if !is_valid_position(chunk, min_y, height, pos, tree_height, |_| 0) {
            return false;
        }
        // `makeCap`: four layers, the top one a block smaller, with the corners cut off.
        let radius = self.config.foliage_radius;
        let cap_state = self
            .config
            .cap_provider
            .get(random, pos, chunk, block_registry);
        for i in tree_height - 3..=tree_height {
            let j = if i < tree_height { radius } else { radius - 1 };
            let k = radius - 2;
            for l in -j..=j {
                for m in -j..=j {
                    let on_x_edge = l == -j || l == j;
                    let on_z_edge = m == -j || m == j;
                    if i < tree_height && on_x_edge == on_z_edge {
                        continue;
                    }
                    let state = with_sides(cap_state, |props| {
                        props.up = i >= tree_height - 1;
                        props.west = l < -k;
                        props.east = l > k;
                        props.north = m < -k;
                        props.south = m > k;
                    });
                    let cap_pos = BlockPos::new(pos.0.x + l, pos.0.y + i, pos.0.z + m);
                    place_mushroom_block(chunk, &cap_pos, state);
                }
            }
        }
        place_trunk(
            chunk,
            block_registry,
            &self.config,
            random,
            pos,
            tree_height,
        );
        true
    }
}
