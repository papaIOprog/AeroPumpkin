use pumpkin_data::block_properties::{DoubleBlockHalf, TallSeagrassLikeProperties};
use pumpkin_data::{Block, BlockId, BlockState};
use pumpkin_util::{math::position::BlockPos, random::RandomGenerator};

use crate::generation::proto_chunk::GenerationCache;
use crate::{
    generation::block_state_provider::BlockStateProvider,
    world::{BlockAccessor, WorldPortalExt},
};

pub struct SimpleBlockFeature {
    pub to_place: BlockStateProvider,
    pub schedule_tick: Option<bool>,
}

impl SimpleBlockFeature {
    pub fn generate<T: GenerationCache>(
        &self,
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        pos: BlockPos,
    ) -> bool {
        let state = self.to_place.get(random, pos, chunk, block_registry);
        let block = Block::from_state_id(state.id);
        let block_accessor: &dyn BlockAccessor = chunk;
        if !block_registry.can_place_at(block, state, block_accessor, &pos) {
            return false;
        }

        // Vanilla `SimpleBlockFeature.place`: `DoublePlantBlock` needs air above and places both halves.
        if matches!(
            block.id,
            BlockId::TALL_GRASS
                | BlockId::LARGE_FERN
                | BlockId::PITCHER_PLANT
                | BlockId::SUNFLOWER
                | BlockId::LILAC
                | BlockId::PEONY
                | BlockId::ROSE_BUSH
        ) {
            let above = pos.up();
            if !chunk.is_air(&above.0) {
                return false;
            }
            let mut lower = TallSeagrassLikeProperties::from_state_id(state.id);
            lower.half = DoubleBlockHalf::Lower;
            let mut upper = lower;
            upper.half = DoubleBlockHalf::Upper;
            chunk.set_block_state(&pos.0, BlockState::from_id(lower.to_state_id(block)));
            chunk.set_block_state(&above.0, BlockState::from_id(upper.to_state_id(block)));
        } else {
            chunk.set_block_state(&pos.0, state);
        }
        true
    }
}
