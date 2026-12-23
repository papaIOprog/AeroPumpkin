use pumpkin_data::tag::Taggable;
use pumpkin_data::{
    Block, BlockState,
    block_properties::{BlockProperties, BrownMushroomBlockLikeProperties},
    tag,
};
use pumpkin_util::{
    math::position::BlockPos,
    random::{RandomGenerator, RandomImpl},
};

use crate::generation::block_state_provider::BlockStateProvider;
use crate::generation::proto_chunk::GenerationCache;
use crate::world::WorldPortalExt;

/// Vanilla `HugeMushroomFeatureConfiguration`: the cap and stem providers and the cap radius.
pub struct HugeMushroomConfiguration {
    pub foliage_radius: i32,
    pub cap_provider: BlockStateProvider,
    pub stem_provider: BlockStateProvider,
}

/// Vanilla `AbstractHugeMushroomFeature.getTreeHeight`: 4 to 6, doubled one time in twelve.
pub fn mushroom_tree_height(random: &mut RandomGenerator) -> i32 {
    let mut height = random.next_bounded_i32(3) + 4;
    if random.next_bounded_i32(12) == 0 {
        height *= 2;
    }
    height
}

/// Vanilla `isValidPosition`: the block below is dirt or a mushroom grow block, and every block
/// within `radius_for_height` of the trunk column, up to the cap, is air or leaves.
pub fn is_valid_position<T: GenerationCache>(
    chunk: &T,
    min_y: i8,
    height: u16,
    pos: BlockPos,
    tree_height: i32,
    radius_for_height: impl Fn(i32) -> i32,
) -> bool {
    let min_y = i32::from(min_y);
    if pos.0.y < min_y + 1 || pos.0.y + tree_height + 1 >= min_y + i32::from(height) {
        return false;
    }
    let below_state = GenerationCache::get_block_state(chunk, &pos.down().0);
    let below_block = Block::from_state_id(below_state);
    if !below_block.has_tag(&tag::Block::MINECRAFT_DIRT)
        && !below_block.has_tag(&tag::Block::MINECRAFT_MUSHROOM_GROW_BLOCK)
    {
        return false;
    }
    for dy in 0..=tree_height {
        let radius = radius_for_height(dy);
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let check_pos = BlockPos::new(pos.0.x + dx, pos.0.y + dy, pos.0.z + dz);
                let (block, state) = chunk.get_block_and_state(&check_pos);
                if !state.is_air() && !block.has_tag(&tag::Block::MINECRAFT_LEAVES) {
                    return false;
                }
            }
        }
    }
    true
}

/// Vanilla `setBlock`: a cap or stem block goes wherever the existing block does not render
/// solid (`!isSolidRender`), so plants, water and air give way to it.
pub fn place_mushroom_block<T: GenerationCache>(
    chunk: &mut T,
    pos: &BlockPos,
    state: &'static BlockState,
) {
    let (_, current_state) = chunk.get_block_and_state(pos);
    if !current_state.is_solid_render() {
        chunk.set_block_state(&pos.0, state);
    }
}

/// The provider's cap state with the given sides set, like vanilla's `setValue` calls on the
/// `HugeMushroomBlock` properties.
pub fn with_sides(
    state: &'static BlockState,
    sides: impl FnOnce(&mut BrownMushroomBlockLikeProperties),
) -> &'static BlockState {
    let block = Block::from_state_id(state.id);
    if !BrownMushroomBlockLikeProperties::handles_block_id(block.id) {
        return state;
    }
    let mut props = BrownMushroomBlockLikeProperties::from_state_id(state.id);
    sides(&mut props);
    BlockState::from_id(props.to_state_id(block))
}

/// Vanilla `placeTrunk`: the stem column up to (not including) the cap, over non-solid blocks.
pub fn place_trunk<T: GenerationCache>(
    chunk: &mut T,
    block_registry: &dyn WorldPortalExt,
    config: &HugeMushroomConfiguration,
    random: &mut RandomGenerator,
    pos: BlockPos,
    tree_height: i32,
) {
    let stem_state = config.stem_provider.get(random, pos, chunk, block_registry);
    for i in 0..tree_height {
        place_mushroom_block(chunk, &pos.up_height(i), stem_state);
    }
}
