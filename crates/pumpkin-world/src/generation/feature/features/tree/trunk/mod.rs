use fancy::FancyTrunkPlacer;
use pumpkin_data::{Block, BlockState, tag};
use pumpkin_util::{
    math::position::BlockPos,
    random::{RandomGenerator, RandomImpl},
};

use straight::StraightTrunkPlacer;

use super::{TreeFeature, TreeNode};
use crate::generation::block_state_provider::BlockStateProvider;
use crate::generation::feature::features::tree::trunk::{
    bending::BendingTrunkPlacer, cherry::CherryTrunkPlacer, dark_oak::DarkOakTrunkPlacer,
    forking::ForkingTrunkPlacer, giant::GiantTrunkPlacer, mega_jungle::MegaJungleTrunkPlacer,
    poplar::PoplarTrunkPlacer, upwards_branching::UpwardsBranchingTrunkPlacer,
};
use crate::generation::proto_chunk::GenerationCache;
use crate::world::WorldPortalExt;

pub mod bending;
pub mod cherry;
pub mod dark_oak;
pub mod fancy;
pub mod forking;
pub mod giant;
pub mod mega_jungle;
pub mod poplar;
pub mod straight;
pub mod upwards_branching;

pub struct TrunkPlacer {
    pub base_height: u8,
    pub height_rand_a: u8,
    pub height_rand_b: u8,
    pub r#type: TrunkType,
}

impl TrunkPlacer {
    pub fn get_height(&self, random: &mut RandomGenerator) -> u32 {
        self.base_height as u32
            + random.next_bounded_i32(self.height_rand_a as i32 + 1) as u32
            + random.next_bounded_i32(self.height_rand_b as i32 + 1) as u32
    }

    /// Vanilla `TrunkPlacer.isFree`: valid tree position or any log, respecting
    /// `UpwardsBranchingTrunkPlacer.canGrowThrough`.
    pub fn is_free<T: GenerationCache>(&self, chunk: &T, pos: &BlockPos) -> bool {
        let state = GenerationCache::get_block_state(chunk, &pos.0);
        let id = state.to_block_id();
        if TreeFeature::can_replace_or_log(state.to_state(), id) {
            return true;
        }
        if let TrunkType::UpwardsBranching(up) = &self.r#type {
            return up.can_grow_through.contains(&id.as_u16());
        }
        false
    }

    fn is_dirt<T: GenerationCache>(chunk: &T, pos: &BlockPos) -> bool {
        let id = GenerationCache::get_block_state(chunk, &pos.0).to_block_id();
        id.has_tag(tag::Block::MINECRAFT_DIRT)
            && id != Block::GRASS_BLOCK.id
            && id != Block::MYCELIUM.id
    }

    /// Vanilla `TrunkPlacer.setDirtAt`: writes `dirtProvider` only when `forceDirt` or the
    /// block below is not already non-grass/non-mycelium dirt.
    pub fn set_dirt<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        pos: &BlockPos,
        below_trunk_provider: &BlockStateProvider,
        force_dirt: bool,
    ) {
        if (force_dirt || !Self::is_dirt(chunk, pos))
            && let Some(state) =
                below_trunk_provider.get_optional(block_registry, chunk, random, *pos)
        {
            chunk.set_block_state(&pos.0, state);
        }
    }

    pub fn place<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        pos: &BlockPos,
        trunk_provider: &BlockStateProvider,
    ) -> bool {
        Self::place_with(block_registry, chunk, random, pos, trunk_provider, |s| s)
    }

    pub fn place_with<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        pos: &BlockPos,
        trunk_provider: &BlockStateProvider,
        transform: impl FnOnce(&'static BlockState) -> &'static BlockState,
    ) -> bool {
        let block = GenerationCache::get_block_state(chunk, &pos.0);
        if TreeFeature::can_replace(block.to_state(), block.to_block_id()) {
            let state = transform(trunk_provider.get(random, *pos, chunk, block_registry));
            chunk.set_block_state(&pos.0, state);
            return true;
        }
        false
    }

    pub fn try_place<T: GenerationCache>(
        block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        random: &mut RandomGenerator,
        pos: &BlockPos,
        trunk_provider: &BlockStateProvider,
    ) -> bool {
        let block = GenerationCache::get_block_state(chunk, &pos.0);
        if TreeFeature::can_replace_or_log(block.to_state(), block.to_block_id()) {
            return Self::place(block_registry, chunk, random, pos, trunk_provider);
        }
        false
    }

    #[expect(clippy::too_many_arguments)]
    pub fn generate<T: GenerationCache>(
        &self,
        block_registry: &dyn WorldPortalExt,
        height: u32,
        start_pos: BlockPos,
        chunk: &mut T,
        random: &mut RandomGenerator,
        below_trunk_provider: &BlockStateProvider,
        trunk_provider: &BlockStateProvider,
        force_dirt: bool,
    ) -> (Vec<TreeNode>, Vec<BlockPos>) {
        self.r#type.generate(
            block_registry,
            self,
            height,
            start_pos,
            chunk,
            random,
            below_trunk_provider,
            trunk_provider,
            force_dirt,
        )
    }
}

pub enum TrunkType {
    Straight(StraightTrunkPlacer),
    Forking(ForkingTrunkPlacer),
    Giant(GiantTrunkPlacer),
    MegaJungle(MegaJungleTrunkPlacer),
    DarkOak(DarkOakTrunkPlacer),
    Fancy(FancyTrunkPlacer),
    Bending(BendingTrunkPlacer),
    UpwardsBranching(UpwardsBranchingTrunkPlacer),
    Cherry(CherryTrunkPlacer),
    Poplar(PoplarTrunkPlacer),
}

impl TrunkType {
    #[expect(clippy::too_many_arguments)]
    #[expect(clippy::too_many_lines)]
    pub fn generate<T: GenerationCache>(
        &self,
        block_registry: &dyn WorldPortalExt,
        placer: &TrunkPlacer,
        height: u32,
        start_pos: BlockPos,
        chunk: &mut T,
        random: &mut RandomGenerator,
        below_trunk_provider: &BlockStateProvider,
        trunk_provider: &BlockStateProvider,
        force_dirt: bool,
    ) -> (Vec<TreeNode>, Vec<BlockPos>) {
        match self {
            Self::Straight(_) => StraightTrunkPlacer::generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::Forking(_) => ForkingTrunkPlacer::generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::Giant(_) => GiantTrunkPlacer::generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::MegaJungle(_) => MegaJungleTrunkPlacer::generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::DarkOak(_) => DarkOakTrunkPlacer::generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::Fancy(_) => FancyTrunkPlacer::generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::Bending(bending) => bending.generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::UpwardsBranching(upwards_branching) => upwards_branching.generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::Cherry(cherry) => cherry.generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
            Self::Poplar(poplar) => poplar.generate(
                block_registry,
                placer,
                height,
                start_pos,
                chunk,
                random,
                below_trunk_provider,
                trunk_provider,
                force_dirt,
            ),
        }
    }
}
