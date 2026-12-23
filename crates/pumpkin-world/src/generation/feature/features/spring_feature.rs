use std::collections::HashSet;

use pumpkin_data::fluid::Fluid;
use pumpkin_data::tag::{RegistryKey, get_tag_ids};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState};
use pumpkin_util::{math::position::BlockPos, random::RandomGenerator};

use crate::generation::proto_chunk::GenerationCache;
use crate::generation::structure::template::processor::check_block_has_tag;
use crate::world::WorldPortalExt;

pub struct SpringFeatureFeature {
    pub state: &'static BlockState,
    pub requires_block_below: bool,
    pub rock_count: i32,
    pub hole_count: i32,
    pub valid_blocks: BlockWrapper,
}

/// A vanilla `HolderSet<Block>`: block ids (`minecraft:stone`) or a tag (`#minecraft:...`).
pub enum BlockWrapper {
    Single(String),
    Multi(Vec<String>),
}

impl BlockWrapper {
    fn contains(&self, block: &Block) -> bool {
        match self {
            Self::Single(s) => Self::entry_contains(s, block),
            Self::Multi(h) => h.iter().any(|s| Self::entry_contains(s, block)),
        }
    }

    /// Every block of the set, with tags expanded to their members.
    #[must_use]
    pub fn block_ids(&self) -> HashSet<BlockId> {
        let entries: &[String] = match self {
            Self::Single(s) => std::slice::from_ref(s),
            Self::Multi(h) => h,
        };
        let mut ids = HashSet::new();
        for entry in entries {
            if let Some(tag) = entry.strip_prefix('#') {
                if let Some(members) = get_tag_ids(RegistryKey::Block, tag) {
                    ids.extend(members.iter().filter_map(|&id| BlockId::new(id)));
                }
            } else if let Some(block) = Block::from_name(entry) {
                ids.insert(block.id);
            }
        }
        ids
    }

    fn entry_contains(entry: &str, block: &Block) -> bool {
        entry.strip_prefix('#').map_or_else(
            || Block::from_name(entry).is_some_and(|entry| entry.id == block.id),
            |tag| check_block_has_tag(block.id, tag),
        )
    }
}

impl SpringFeatureFeature {
    pub fn generate<T: GenerationCache>(
        &self,
        _block_registry: &dyn WorldPortalExt,
        chunk: &mut T,
        _random: &mut RandomGenerator,
        pos: BlockPos,
    ) -> bool {
        let valid_blocks = &self.valid_blocks;

        if !valid_blocks.contains(GenerationCache::get_block_state(chunk, &pos.up().0).to_block()) {
            return false;
        }
        if self.requires_block_below
            && !valid_blocks.contains(
                GenerationCache::get_block_state(
                    chunk,
                    &pos.offset(BlockDirection::Down.to_offset()).0,
                )
                .to_block(),
            )
        {
            return false;
        }
        let state = GenerationCache::get_block_state(chunk, &pos.0);
        if !state.to_state().is_air() && !valid_blocks.contains(state.to_block()) {
            return false;
        }

        let mut valid = 0;
        if valid_blocks.contains(
            GenerationCache::get_block_state(
                chunk,
                &pos.offset(BlockDirection::West.to_offset()).0,
            )
            .to_block(),
        ) {
            valid += 1;
        }
        if valid_blocks.contains(
            GenerationCache::get_block_state(
                chunk,
                &pos.offset(BlockDirection::East.to_offset()).0,
            )
            .to_block(),
        ) {
            valid += 1;
        }
        if valid_blocks.contains(
            GenerationCache::get_block_state(
                chunk,
                &pos.offset(BlockDirection::North.to_offset()).0,
            )
            .to_block(),
        ) {
            valid += 1;
        }
        if valid_blocks.contains(
            GenerationCache::get_block_state(
                chunk,
                &pos.offset(BlockDirection::South.to_offset()).0,
            )
            .to_block(),
        ) {
            valid += 1;
        }
        if valid_blocks.contains(
            GenerationCache::get_block_state(
                chunk,
                &pos.offset(BlockDirection::Down.to_offset()).0,
            )
            .to_block(),
        ) {
            valid += 1;
        }
        let mut air = 0;
        if chunk.is_air(&pos.offset(BlockDirection::West.to_offset()).0) {
            air += 1;
        }
        if chunk.is_air(&pos.offset(BlockDirection::East.to_offset()).0) {
            air += 1;
        }
        if chunk.is_air(&pos.offset(BlockDirection::North.to_offset()).0) {
            air += 1;
        }
        if chunk.is_air(&pos.offset(BlockDirection::South.to_offset()).0) {
            air += 1;
        }
        if chunk.is_air(&pos.offset(BlockDirection::Down.to_offset()).0) {
            air += 1;
        }
        if valid == self.rock_count && air == self.hole_count {
            chunk.set_block_state(&pos.0, self.state);
            // `scheduleTick(pos, state.getType(), 0)`: the spring flows as soon as the chunk ticks.
            let fluid = match self.state.id.to_block_id() {
                id if id == Block::LAVA.id => &Fluid::LAVA,
                id if id == Block::WATER.id => &Fluid::WATER,
                _ => return true,
            };
            chunk.schedule_fluid_tick(pos.0.x, pos.0.y, pos.0.z, fluid);
            return true;
        }
        false
    }
}
