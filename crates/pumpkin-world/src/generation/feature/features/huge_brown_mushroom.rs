use pumpkin_util::{math::position::BlockPos, random::RandomGenerator};

use super::huge_mushroom::{
    HugeMushroomConfiguration, is_valid_position, mushroom_tree_height, place_mushroom_block,
    place_trunk, with_sides,
};
use crate::generation::proto_chunk::GenerationCache;
use crate::world::WorldPortalExt;

/// Vanilla `HugeBrownMushroomFeature`.
pub struct HugeBrownMushroomFeature {
    pub config: HugeMushroomConfiguration,
}

impl HugeBrownMushroomFeature {
    /// Vanilla `getTreeRadiusForHeight(-1, -1, radius, y)`: nothing up to y 3, the full radius
    /// above.
    const fn tree_radius_for_height(radius: i32, y: i32) -> i32 {
        if y <= 3 { 0 } else { radius }
    }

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
        let radius = self.config.foliage_radius;
        if !is_valid_position(chunk, min_y, height, pos, tree_height, |y| {
            Self::tree_radius_for_height(radius, y)
        }) {
            return false;
        }
        // `makeCap`: a radius-sized ring minus the corners on top of the stem.
        let cap_state = self
            .config
            .cap_provider
            .get(random, pos, chunk, block_registry);
        let cap_y = pos.0.y + tree_height;
        for j in -radius..=radius {
            for k in -radius..=radius {
                let west_edge = j == -radius;
                let east_edge = j == radius;
                let north_edge = k == -radius;
                let south_edge = k == radius;
                let on_x_edge = west_edge || east_edge;
                let on_z_edge = north_edge || south_edge;
                if on_x_edge && on_z_edge {
                    continue;
                }
                let state = with_sides(cap_state, |props| {
                    props.west = west_edge || (on_z_edge && j == 1 - radius);
                    props.east = east_edge || (on_z_edge && j == radius - 1);
                    props.north = north_edge || (on_x_edge && k == 1 - radius);
                    props.south = south_edge || (on_x_edge && k == radius - 1);
                });
                let cap_pos = BlockPos::new(pos.0.x + j, cap_y, pos.0.z + k);
                place_mushroom_block(chunk, &cap_pos, state);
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
