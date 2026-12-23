use crate::generation::structure::placement::GlobalStructureCache;
use std::sync::{Arc, LazyLock};

use pumpkin_data::block_properties::is_air;
use pumpkin_data::chunk::DoublePerlinNoiseParameters;
use pumpkin_data::fluid::{Fluid, FluidState};
use pumpkin_data::structures::{
    Structure, StructureKeys, StructurePlacementType, StructureSet, WeightedEntry,
};
use pumpkin_data::tag::RegistryKey;
use pumpkin_data::{Block, BlockState, block_properties::blocks_movement, chunk::Biome};
use pumpkin_data::{BlockId, BlockStateId, tag};
use pumpkin_util::random::xoroshiro128::XoroshiroSplitter;
use pumpkin_util::random::{RandomImpl, get_large_feature_seed, legacy_rand::LegacyRand};
use pumpkin_util::{
    HeightMap,
    math::{block_box::BlockBox, position::BlockPos, vector3::Vector3},
    random::{RandomGenerator, get_decorator_seed, worldgen_random::WorldgenRandom},
};
use rustc_hash::FxHashMap;

use super::{
    GlobalRandomConfig, biome_coords,
    blender::{Blender, BlenderImpl},
    feature::placed_features::PLACED_FEATURES,
    feature_order::select_features,
    noise::router::{
        multi_noise_sampler::MultiNoiseSampler, proto_noise_router::DoublePerlinNoiseBuilder,
        surface_height_sampler::SurfaceHeightEstimateSampler,
    },
    positions::chunk_pos::{start_block_x, start_block_z},
    section_coords,
    surface::{MaterialRuleContext, estimate_surface_height, terrain::SurfaceTerrainBuilder},
};
use crate::biome::BiomeSupplier;
use crate::chunk::format::LightContainer;
use crate::chunk::palette::BlockPalette;
use crate::chunk::{ChunkData, ChunkHeightmapType, ChunkHeightmaps, ChunkLight};
use crate::chunk_system::{StagedChunkEnum, generation_cache::SurfaceBiomeNeighborhood};
use crate::generation::height_limit::HeightLimitView;
use crate::generation::noise::aquifer_sampler::{FluidLevel, FluidLevelSamplerImpl};
use crate::generation::noise::perlin::DoublePerlinNoiseSampler;
use crate::generation::noise::router::density_volume::DensityVolume;
use crate::generation::noise::router::surface_height_sampler::SurfaceHeightSamplerBuilderOptions;
use crate::generation::noise::{CHUNK_DIM, ChunkNoiseGenerator, LAVA_BLOCK, WATER_BLOCK};
use crate::generation::section_coords::section_to_block;
use crate::generation::structure::lazily_generate_structure;
use crate::generation::structure::placement::should_generate_structure;
use crate::generation::structure::structures::{
    StructureGeneratorContext, StructureInstance, create_chunk_random,
};
use crate::generation::structure::try_generate_structure;
use crate::generation::surface::rule::try_apply_material_rule;
use crate::{
    chunk::CHUNK_AREA,
    generation::{biome, positions::chunk_pos},
    world::{BlockAccessor, WorldPortalExt},
};
use pumpkin_data::tag::get_tag_ids;
use pumpkin_nbt::compound::NbtCompound;

use crate::generation::structure::template::BlockPlacer;
use crate::tick::{ScheduledTick, TickPriority};

pub trait GenerationCache: HeightLimitView + BlockAccessor {
    fn get_center_chunk_mut(&mut self) -> &mut ProtoChunk;
    fn get_center_chunk(&self) -> &ProtoChunk;

    fn get_chunk_mut(&mut self, chunk_x: i32, chunk_z: i32) -> Option<&mut ProtoChunk>;
    fn get_chunk(&self, chunk_x: i32, chunk_z: i32) -> Option<&ProtoChunk>;
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.get_chunk(chunk_x, chunk_z).is_some()
    }

    fn try_get_proto_chunk(&self, chunk_x: i32, chunk_z: i32) -> Option<&ProtoChunk>;

    fn get_block_state(&self, pos: &Vector3<i32>) -> BlockStateId;
    fn get_fluid_and_fluid_state(&self, position: &Vector3<i32>) -> (Fluid, FluidState);
    fn set_block_state(&mut self, pos: &Vector3<i32>, block_state: &BlockState);
    fn add_block_entity(&mut self, pos: &Vector3<i32>, nbt: NbtCompound);
    fn top_motion_blocking_block_height_exclusive(&self, x: i32, z: i32) -> i32;
    fn top_motion_blocking_block_no_leaves_height_exclusive(&self, x: i32, z: i32) -> i32;
    fn get_top_y(&self, heightmap: &HeightMap, x: i32, z: i32) -> i32;
    fn top_block_height_exclusive(&self, x: i32, z: i32) -> i32;
    fn ocean_floor_height_exclusive(&self, x: i32, z: i32) -> i32;
    fn is_air(&self, local_pos: &Vector3<i32>) -> bool;
    fn get_biome_for_terrain_gen(&self, x: i32, y: i32, z: i32) -> &'static Biome;
    fn get_blending_data(
        &self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Option<&crate::generation::blender::blending_data::BlendingData>;
    /// Vanilla `LevelWriter.scheduleTick(pos, fluid, 0)`: the fluid ticks once the chunk is live,
    /// so a placed spring starts flowing.
    fn schedule_fluid_tick(&mut self, _x: i32, _y: i32, _z: i32, _fluid: &'static Fluid) {}
    fn get_sea_level(&self) -> i32 {
        63
    }
}

const AIR_BLOCK: Block = Block::AIR;

pub struct StandardChunkFluidLevelSampler {
    top_fluid: FluidLevel,
    bottom_fluid: FluidLevel,
    bottom_y: i32,
}

impl StandardChunkFluidLevelSampler {
    #[must_use]
    pub fn new(top_fluid: FluidLevel, bottom_fluid: FluidLevel) -> Self {
        let bottom_y = top_fluid
            .max_y_exclusive()
            .min(bottom_fluid.max_y_exclusive());
        Self {
            top_fluid,
            bottom_fluid,
            bottom_y,
        }
    }
}

impl FluidLevelSamplerImpl for StandardChunkFluidLevelSampler {
    fn get_fluid_level(&self, _x: i32, y: i32, _z: i32) -> &FluidLevel {
        if y < self.bottom_y {
            &self.bottom_fluid
        } else {
            &self.top_fluid
        }
    }
}

pub struct ProtoChunk {
    pub x: i32,
    pub z: i32,
    pub default_block: &'static BlockState,
    biome_mixer_seed: i64,
    pub(crate) flat_block_map: Vec<BlockStateId>,
    pub flat_biome_map: Box<[u8]>,
    pub flat_surface_height_map: [i16; CHUNK_AREA],
    pub flat_ocean_floor_height_map: [i16; CHUNK_AREA],
    pub flat_motion_blocking_height_map: [i16; CHUNK_AREA],
    pub flat_motion_blocking_no_leaves_height_map: [i16; CHUNK_AREA],
    /// The `_WG` maps as the carvers step left them. Vanilla stops updating those once the
    /// features step starts (`ChunkStatus.CARVERS.heightmapsAfter()` is the final set only), so
    /// structure and feature blocks never move the height that `HeightmapPlacement` and the
    /// ruined portal's netherrack read. `i16::MIN` until the features step freezes them.
    frozen_surface_wg: [i16; CHUNK_AREA],
    frozen_ocean_floor_wg: [i16; CHUNK_AREA],
    structure_starts: FxHashMap<StructureKeys, StructureInstance>,

    height: u16,
    bottom_y: i8,
    generation_height: u16,
    generation_bottom_y: i8,
    pub stage: StagedChunkEnum,
    pub light: ChunkLight,
    pub blending_data: Option<crate::generation::blender::blending_data::BlendingData>,
    pub pending_block_entities: Vec<NbtCompound>,
    pending_structure_entities: Vec<NbtCompound>,
    pub fluid_ticks: Vec<ScheduledTick<&'static Fluid>>,
}

pub struct TerrainCache {
    pub terrain_builder: SurfaceTerrainBuilder,
    pub surface_noise: DoublePerlinNoiseSampler,
    pub secondary_noise: DoublePerlinNoiseSampler,
}

impl TerrainCache {
    #[must_use]
    pub fn from_random(random_config: &GlobalRandomConfig) -> Self {
        let random = &random_config.base_random_deriver;
        let terrain_builder = SurfaceTerrainBuilder::new(random);
        let surface_noise = DoublePerlinNoiseBuilder::get_noise_sampler_for_id(
            &random_config.base_random_deriver,
            &DoublePerlinNoiseParameters::SURFACE,
        );
        let secondary_noise = DoublePerlinNoiseBuilder::get_noise_sampler_for_id(
            &random_config.base_random_deriver,
            &DoublePerlinNoiseParameters::SURFACE_SECONDARY,
        );
        Self {
            terrain_builder,
            surface_noise,
            secondary_noise,
        }
    }
}

/// Every registered structure per decoration step, in id order. The index of a structure
/// in its step's list is what `setFeatureSeed` numbers it by, and vanilla counts the whole
/// list whether or not the chunk holds a start for each.
static STRUCTURES_PER_STEP: LazyLock<Vec<Vec<StructureKeys>>> = LazyLock::new(|| {
    let mut keys: Vec<StructureKeys> = StructureSet::ALL
        .iter()
        .flat_map(|set| set.structures.iter().map(|entry| entry.structure))
        .collect();
    keys.sort_unstable_by(|a, b| a.to_name().cmp(b.to_name()));
    keys.dedup();
    let steps = keys
        .iter()
        .map(|key| Structure::get(key).step.ordinal())
        .max()
        .unwrap_or(0)
        + 1;
    let mut per_step = vec![Vec::new(); steps];
    for key in keys {
        per_step[Structure::get(&key).step.ordinal()].push(key);
    }
    per_step
});

impl ProtoChunk {
    #[must_use]
    pub const fn get_sea_level(&self) -> i32 {
        63
    }

    #[cfg(test)]
    pub(crate) fn has_structure(&self, key: StructureKeys) -> bool {
        self.structure_starts.contains_key(&key)
    }

    #[must_use]
    pub fn new(x: i32, z: i32, generator: &super::generator::WorldGenerator) -> Self {
        let dimension = generator.dimension();
        let height = dimension.height as u16;
        let bottom_y = dimension.min_y as i8;
        let section_count = (height as usize) / 16;

        let (generation_height, generation_bottom_y) = match generator {
            super::generator::WorldGenerator::Noise(noise_gen) => {
                let shape = noise_gen
                    .settings
                    .shape
                    .trim_height(bottom_y, (dimension.min_y + dimension.height) as u16);
                (shape.height, shape.min_y)
            }
            super::generator::WorldGenerator::Flat(_)
            | super::generator::WorldGenerator::Custom(_) => (height, bottom_y),
        };

        let default_block = match generator {
            super::generator::WorldGenerator::Noise(noise_gen) => noise_gen.default_block,
            super::generator::WorldGenerator::Flat(_) => Block::AIR.default_state,
            super::generator::WorldGenerator::Custom(custom_gen) => custom_gen.default_block(),
        };
        let biome_mixer_seed = match generator {
            super::generator::WorldGenerator::Noise(noise_gen) => noise_gen.biome_mixer_seed,
            super::generator::WorldGenerator::Flat(flat_gen) => {
                crate::biome::hash_seed(flat_gen.seed)
            }
            super::generator::WorldGenerator::Custom(custom_gen) => custom_gen.biome_mixer_seed(),
        };

        let default_heightmap = [i16::MIN; CHUNK_AREA];
        Self {
            x,
            z,
            default_block,
            biome_mixer_seed,
            flat_block_map: Vec::new(),
            flat_biome_map: vec![
                Biome::PLAINS.id;
                biome_coords::from_block(CHUNK_DIM as i32) as usize
                    * biome_coords::from_block(CHUNK_DIM as i32) as usize
                    * biome_coords::from_block(height as i32) as usize
            ]
            .into_boxed_slice(),
            flat_surface_height_map: default_heightmap,
            flat_ocean_floor_height_map: default_heightmap,
            flat_motion_blocking_height_map: default_heightmap,
            flat_motion_blocking_no_leaves_height_map: default_heightmap,
            frozen_surface_wg: default_heightmap,
            frozen_ocean_floor_wg: default_heightmap,
            structure_starts: FxHashMap::default(),
            height,
            bottom_y,
            generation_height,
            generation_bottom_y,
            stage: StagedChunkEnum::Empty,
            light: ChunkLight {
                sky_light: (0..section_count)
                    .map(|_| LightContainer::new_empty(0))
                    .collect(),
                block_light: (0..section_count)
                    .map(|_| LightContainer::new_empty(0))
                    .collect(),
            },
            blending_data: None,
            pending_block_entities: Vec::new(),
            pending_structure_entities: Vec::new(),
            fluid_ticks: Vec::new(),
        }
    }

    #[must_use]
    pub fn from_chunk_data(
        chunk_data: &ChunkData,
        generator: &super::generator::WorldGenerator,
    ) -> Self {
        let mut proto_chunk = Self::new(chunk_data.x, chunk_data.z, generator);

        proto_chunk.light = chunk_data
            .light_engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        proto_chunk
            .blending_data
            .clone_from(&chunk_data.blending_data);

        // Chunks loaded from disk carry their block entities in the chunk data.
        // Keep them so the world can create the block entities when the chunk
        // becomes active, and so saving the chunk again does not drop them.
        proto_chunk.pending_block_entities = chunk_data
            .pending_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();

        let section_data = &chunk_data.section;
        let heightmap_data = chunk_data
            .heightmap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let block_sections_guard = section_data
            .block_sections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let biome_sections_guard = section_data
            .biome_sections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let height = i32::from(proto_chunk.height());
        let y_offset = section_data.min_y - i32::from(proto_chunk.bottom_y());
        for (section_idx, block_palette) in block_sections_guard.iter().enumerate() {
            let section_base_y = section_idx as i32 * 16;

            if section_base_y >= height {
                continue;
            }

            // A new proto chunk is all air, so only other blocks need copying. The heightmaps
            // are restored below instead of being updated block by block.
            if !matches!(block_palette, BlockPalette::Homogeneous(id) if *id == BlockStateId::AIR) {
                for x in 0..16 {
                    for y in 0..16 {
                        let local_y = section_base_y + y as i32 + y_offset;
                        if !(0..height).contains(&local_y) {
                            continue;
                        }
                        for z in 0..16 {
                            let block_state_id = block_palette.get(x, y, z);
                            if block_state_id != BlockStateId::AIR {
                                let index =
                                    Self::local_pos_to_block_index(x as i32, local_y, z as i32);
                                if index >= proto_chunk.flat_block_map.len() {
                                    proto_chunk.reserve_block_section(local_y);
                                }
                                proto_chunk.flat_block_map[index] = block_state_id;
                            }
                        }
                    }
                }
            }

            if let Some(biome_palette) = biome_sections_guard.get(section_idx) {
                for x in 0..4 {
                    for y in 0..4 {
                        for z in 0..4 {
                            let biome_id = biome_palette.get(x, y, z);
                            let biome_y_idx = (section_idx * 4) + y;
                            let index = proto_chunk.local_biome_pos_to_biome_index(
                                x as i32,
                                biome_y_idx as i32,
                                z as i32,
                            );
                            proto_chunk.flat_biome_map[index] = biome_id;
                        }
                    }
                }
            }
        }
        drop(block_sections_guard);
        drop(biome_sections_guard);

        proto_chunk.restore_heightmaps(&heightmap_data, section_data.min_y);

        let saved_stage = StagedChunkEnum::from(chunk_data.status);
        // Structure starts and references are transient proto-chunk data, so a chunk
        // resumed before the features stage must rebuild them or structures crossing
        // the unload boundary would be truncated. The rebuild expands jigsaws, which
        // can take seconds per chunk, so it must not run here: this loads on the io
        // workers, and expanding structures inline starves every other chunk load (the
        // whole generation pipeline stalls behind the io channel). Reset the stage
        // instead and let the scheduler's stage tasks redo the structure stages on the
        // generation pool. Chunks saved past the noise stage re-run their later stages
        // too; generation is deterministic, so that is wasted work, not wrong output.
        proto_chunk.stage = if (StagedChunkEnum::StructureStart..StagedChunkEnum::Features)
            .contains(&saved_stage)
        {
            StagedChunkEnum::Biomes
        } else {
            saved_stage
        };
        proto_chunk
    }

    /// Restores the heightmaps of a chunk resumed from disk. The saved heightmaps are read
    /// back; the ocean floor heightmap is not saved, so it is taken from the blocks.
    fn restore_heightmaps(&mut self, heightmap_data: &ChunkHeightmaps, min_y: i32) {
        let populated_height = (self.flat_block_map.len() / CHUNK_AREA) as i32;
        let bottom_y = i32::from(self.bottom_y());
        for z in 0..16 {
            for x in 0..16 {
                let index = Self::local_position_to_height_map_index(x, z);

                self.flat_motion_blocking_height_map[index] =
                    heightmap_data.get(ChunkHeightmapType::MotionBlocking, x, z, min_y) as i16;

                self.flat_motion_blocking_no_leaves_height_map[index] =
                    heightmap_data.get(ChunkHeightmapType::MotionBlockingNoLeaves, x, z, min_y)
                        as i16;

                self.flat_surface_height_map[index] =
                    heightmap_data.get(ChunkHeightmapType::WorldSurface, x, z, min_y) as i16;

                let ocean_floor = (0..populated_height).rev().find(|&local_y| {
                    let state_id =
                        self.flat_block_map[Self::local_pos_to_block_index(x, local_y, z)];
                    if state_id == BlockStateId::AIR {
                        return false;
                    }
                    let state = state_id.to_state();
                    !state.is_air() && blocks_movement(state, BlockId::from_state_id(state_id))
                });
                if let Some(local_y) = ocean_floor {
                    self.flat_ocean_floor_height_map[index] = (bottom_y + local_y) as i16;
                }
            }
        }
    }

    #[inline]
    #[must_use]
    pub const fn stage_id(&self) -> u8 {
        self.stage as u8
    }

    #[must_use]
    pub const fn height(&self) -> u16 {
        self.height
    }

    #[must_use]
    pub const fn bottom_y(&self) -> i8 {
        self.bottom_y
    }

    #[must_use]
    pub const fn generation_height(&self) -> u16 {
        self.generation_height
    }

    #[must_use]
    pub const fn generation_bottom_y(&self) -> i8 {
        self.generation_bottom_y
    }

    pub fn add_block_entity(&mut self, nbt: NbtCompound) {
        if let (Some(x), Some(y), Some(z)) = (nbt.get_int("x"), nbt.get_int("y"), nbt.get_int("z"))
            && let Some(existing) = self.pending_block_entities.iter_mut().find(|existing| {
                existing.get_int("x") == Some(x)
                    && existing.get_int("y") == Some(y)
                    && existing.get_int("z") == Some(z)
            })
        {
            *existing = nbt;
            return;
        }
        self.pending_block_entities.push(nbt);
    }

    pub fn take_pending_block_entities(&mut self) -> Vec<NbtCompound> {
        std::mem::take(&mut self.pending_block_entities)
    }

    pub fn add_structure_entity(&mut self, nbt: NbtCompound) {
        self.pending_structure_entities.push(nbt);
    }

    fn take_pending_structure_entities(&mut self) -> Vec<NbtCompound> {
        std::mem::take(&mut self.pending_structure_entities)
    }

    pub fn schedule_fluid_tick(&mut self, x: i32, y: i32, z: i32, fluid: &'static Fluid) {
        self.fluid_ticks.push(ScheduledTick {
            delay: 0,
            priority: TickPriority::Normal,
            position: BlockPos::new(x, y, z),
            value: fluid,
        });
    }

    /// Vanilla `Heightmap.update(x, y, z, state)`: the map holds the world y of the highest block
    /// that satisfies `matches`. A matching block at or above the top raises it; a block that
    /// does not match replaces the top, and the map drops to the next matching block below.
    #[expect(clippy::too_many_arguments)]
    fn update_height_map(
        map: &mut [i16],
        blocks: &[BlockStateId],
        bottom: i32,
        local_x: i32,
        local_y: i32,
        local_z: i32,
        placed: BlockStateId,
        matches: impl Fn(&'static BlockState, BlockId) -> bool,
    ) {
        let index = Self::local_position_to_height_map_index(local_x, local_z);
        let y = local_y + bottom;
        if y < map[index] as i32 {
            return;
        }
        if matches(placed.to_state(), BlockId::from_state_id(placed)) {
            map[index] = y as i16;
            return;
        }
        let mut below = local_y - 1;
        while below >= 0 {
            let below_state = blocks
                .get(Self::local_pos_to_block_index(local_x, below, local_z))
                .copied()
                .unwrap_or(BlockStateId::AIR);
            let block = BlockId::from_state_id(below_state);
            if matches(below_state.to_state(), block) {
                map[index] = (below + bottom) as i16;
                return;
            }
            below -= 1;
        }
        map[index] = (bottom - 1) as i16;
    }

    #[must_use]
    pub const fn get_top_y(&self, heightmap: &HeightMap, x: i32, z: i32) -> i32 {
        match heightmap {
            HeightMap::WorldSurfaceWg => self.world_surface_wg_height_exclusive(x, z),
            HeightMap::WorldSurface => self.top_block_height_exclusive(x, z),
            HeightMap::OceanFloorWg => self.ocean_floor_wg_height_exclusive(x, z),
            HeightMap::OceanFloor => self.ocean_floor_height_exclusive(x, z),
            HeightMap::MotionBlocking => self.top_motion_blocking_block_height_exclusive(x, z),
            HeightMap::MotionBlockingNoLeaves => {
                self.top_motion_blocking_block_no_leaves_height_exclusive(x, z)
            }
        }
    }

    #[must_use]
    pub const fn top_block_height_exclusive(&self, x: i32, z: i32) -> i32 {
        let index = Self::local_position_to_height_map_index(x & 15, z & 15);
        self.flat_surface_height_map[index] as i32 + 1
    }

    /// Copies the `_WG` maps; runs at the end of the carvers step (again, for chunks that were
    /// loaded partway, before the features step places anything).
    pub const fn freeze_worldgen_heightmaps(&mut self) {
        if self.frozen_surface_wg[0] == i16::MIN {
            self.frozen_surface_wg = self.flat_surface_height_map;
            self.frozen_ocean_floor_wg = self.flat_ocean_floor_height_map;
        }
    }

    #[must_use]
    pub const fn world_surface_wg_height_exclusive(&self, x: i32, z: i32) -> i32 {
        let index = Self::local_position_to_height_map_index(x & 15, z & 15);
        let top = if self.frozen_surface_wg[0] == i16::MIN {
            self.flat_surface_height_map[index]
        } else {
            self.frozen_surface_wg[index]
        };
        top as i32 + 1
    }

    #[must_use]
    pub const fn ocean_floor_wg_height_exclusive(&self, x: i32, z: i32) -> i32 {
        let index = Self::local_position_to_height_map_index(x & 15, z & 15);
        let top = if self.frozen_ocean_floor_wg[0] == i16::MIN {
            self.flat_ocean_floor_height_map[index]
        } else {
            self.frozen_ocean_floor_wg[index]
        };
        top as i32 + 1
    }

    #[must_use]
    pub const fn ocean_floor_height_exclusive(&self, x: i32, z: i32) -> i32 {
        let index = Self::local_position_to_height_map_index(x & 15, z & 15);
        self.flat_ocean_floor_height_map[index] as i32 + 1
    }

    #[must_use]
    pub const fn top_motion_blocking_block_height_exclusive(&self, x: i32, z: i32) -> i32 {
        let index = Self::local_position_to_height_map_index(x & 15, z & 15);
        self.flat_motion_blocking_height_map[index] as i32 + 1
    }

    #[must_use]
    pub const fn top_motion_blocking_block_no_leaves_height_exclusive(
        &self,
        x: i32,
        z: i32,
    ) -> i32 {
        let index = Self::local_position_to_height_map_index(x & 15, z & 15);
        self.flat_motion_blocking_no_leaves_height_map[index] as i32 + 1
    }

    #[inline]
    const fn local_position_to_height_map_index(x: i32, z: i32) -> usize {
        x as usize * CHUNK_DIM as usize + z as usize
    }

    #[inline]
    const fn local_pos_to_block_index(x: i32, y: i32, z: i32) -> usize {
        ((y as usize) >> 4) * BlockPalette::VOLUME
            + (x as usize) * CHUNK_AREA
            + ((y as usize) & 15) * CHUNK_DIM as usize
            + z as usize
    }

    #[inline]
    #[must_use]
    pub const fn local_biome_pos_to_biome_index(&self, x: i32, y: i32, z: i32) -> usize {
        let biome_height = self.height() as usize >> 2;
        biome_height * biome_coords::from_block(CHUNK_DIM as i32) as usize * x as usize
            + biome_coords::from_block(CHUNK_DIM as i32) as usize * y as usize
            + z as usize
    }

    #[inline]
    #[must_use]
    pub fn is_air(&self, local_pos: &Vector3<i32>) -> bool {
        is_air(self.get_block_state(local_pos))
    }

    #[inline]
    #[must_use]
    pub fn get_block_state_raw(&self, x: i32, y: i32, z: i32) -> BlockStateId {
        debug_assert!((0..i32::from(self.height())).contains(&y));
        self.flat_block_map
            .get(Self::local_pos_to_block_index(x, y, z))
            .copied()
            .unwrap_or(BlockStateId::AIR)
    }

    #[inline]
    #[must_use]
    pub fn get_block_state(&self, local_pos: &Vector3<i32>) -> BlockStateId {
        let local_y = local_pos.y - self.bottom_y() as i32;
        if local_y < 0 || local_y >= self.height() as i32 {
            return Block::VOID_AIR.default_state.id;
        }
        self.get_block_state_raw(local_pos.x & 15, local_y, local_pos.z & 15)
    }

    /// Grows `flat_block_map` with air up to the end of the section holding `local_y`. This
    /// happens once per section, so keep it out of the per-block paths.
    #[cold]
    #[inline(never)]
    fn reserve_block_section(&mut self, local_y: i32) {
        let section_end = ((local_y as usize >> 4) + 1) * BlockPalette::VOLUME;
        if section_end > self.flat_block_map.len() {
            self.flat_block_map
                .reserve_exact(section_end - self.flat_block_map.len());
            self.flat_block_map.resize(section_end, BlockStateId::AIR);
        }
    }

    pub fn set_block_state(&mut self, x: i32, y: i32, z: i32, block_state: &BlockState) {
        let local_x = x & 15;
        let local_y = y - self.bottom_y() as i32;
        let local_z = z & 15;

        if local_y < 0 || local_y >= self.height() as i32 {
            return;
        }

        let index = Self::local_pos_to_block_index(local_x, local_y, local_z);
        if index >= self.flat_block_map.len() {
            if block_state.id == BlockStateId::AIR {
                return;
            }
            self.reserve_block_section(local_y);
        } else if self.flat_block_map[index] == block_state.id {
            return;
        }
        self.flat_block_map[index] = block_state.id;

        // Vanilla `Heightmap.update` for each map: a matching block at or above the top raises
        // it, and a block that does not match replaces the top, the map drops to the next
        // matching block below (a carved or emptied surface must not stay the top).
        let placed = self.get_block_state_raw(local_x, local_y, local_z);
        let bottom = self.bottom_y() as i32;
        Self::update_height_map(
            &mut self.flat_surface_height_map,
            &self.flat_block_map,
            bottom,
            local_x,
            local_y,
            local_z,
            placed,
            |state, _| !state.is_air(),
        );
        Self::update_height_map(
            &mut self.flat_ocean_floor_height_map,
            &self.flat_block_map,
            bottom,
            local_x,
            local_y,
            local_z,
            placed,
            blocks_movement,
        );
        Self::update_height_map(
            &mut self.flat_motion_blocking_height_map,
            &self.flat_block_map,
            bottom,
            local_x,
            local_y,
            local_z,
            placed,
            |state, block| blocks_movement(state, block) || state.is_liquid(),
        );
        Self::update_height_map(
            &mut self.flat_motion_blocking_no_leaves_height_map,
            &self.flat_block_map,
            bottom,
            local_x,
            local_y,
            local_z,
            placed,
            |state, block| {
                (blocks_movement(state, block) || state.is_liquid())
                    && !block.has_tag(tag::Block::MINECRAFT_LEAVES)
            },
        );

        // Vanilla's setBlock drops the block entity when the position is
        // overwritten with air; without this, a feature overwriting a
        // cross-chunk placement (an overlapping dungeon filling with
        // cave_air) leaves a dangling pending BE that corrupts the chunk
        // on vanilla import.
        if block_state.is_air() {
            self.pending_block_entities.retain(|nbt| {
                nbt.get_int("x") != Some(x)
                    || nbt.get_int("y") != Some(y)
                    || nbt.get_int("z") != Some(z)
            });
        }
    }

    #[inline]
    #[must_use]
    pub fn get_biome(&self, x: i32, y: i32, z: i32) -> &'static Biome {
        Biome::from_id(self.get_biome_id(x, y, z)).unwrap_or(&Biome::PLAINS)
    }

    #[inline]
    #[must_use]
    pub fn get_biome_id(&self, x: i32, y: i32, z: i32) -> u8 {
        // Vanilla `getSectionIndex` clamps a y above the world to the top section.
        let biome_y = (y - biome_coords::from_block(self.bottom_y() as i32))
            .clamp(0, (self.height() >> 2) as i32 - 1);
        let index = self.local_biome_pos_to_biome_index(x & 3, biome_y, z & 3);
        self.flat_biome_map[index]
    }

    pub fn step_to_biomes(&mut self, generator: &super::generator::VanillaGenerator) {
        debug_assert_eq!(self.stage, StagedChunkEnum::Empty);
        let mut multi_noise_sampler =
            MultiNoiseSampler::generate(&generator.base_router.multi_noise);
        self.populate_biomes(generator, &mut multi_noise_sampler);
        self.stage = StagedChunkEnum::Biomes;
    }

    #[expect(clippy::too_many_lines)]
    pub fn step_to_noise(&mut self, generator: &super::generator::VanillaGenerator) {
        debug_assert_eq!(self.stage, StagedChunkEnum::StructureReferences);
        let settings = generator.settings;
        let generation_shape = &settings.shape;
        let start_x = start_block_x(self.x);
        let start_z = start_block_z(self.z);

        let sampler = StandardChunkFluidLevelSampler::new(
            FluidLevel::new(
                settings.sea_level,
                Block::from_state_id(settings.default_fluid.id),
            ),
            FluidLevel::new(-54, &Block::LAVA),
        );

        let mut beardifier_structures = Vec::new();
        let mut beardifier_junctions = Vec::new();
        let mut any_piece_bounding_box: Option<BlockBox> = None;

        let chunk_start_x = self.start_block_x();
        let chunk_start_z = self.start_block_z();

        for (key, instance) in &self.structure_starts {
            let structure = pumpkin_data::structures::Structure::get(key);
            let terrain_adaptation = structure.terrain_adaptation;

            // Vanilla strictly skips filtering Beardifier parts if adaptation is None early-on
            if terrain_adaptation == pumpkin_data::structures::TerrainAdaptation::None {
                continue;
            }

            let collector = match instance {
                StructureInstance::Start(pos) => &pos.collector,
                StructureInstance::Reference { start, .. } => &start.collector,
            };

            let collector = collector
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for piece in &collector.pieces {
                let bounding_box = piece.get_structure_piece().bounding_box;

                // Match `piece.isCloseToChunk(chunkPos, 12)`
                // Validates if an expansion 12 blocks out covers the chunk borders
                if !bounding_box.intersects_raw_xz(
                    chunk_start_x - 12,
                    chunk_start_z - 12,
                    chunk_start_x + 15 + 12,
                    chunk_start_z + 15 + 12,
                ) {
                    continue;
                }

                let mut ground_level_delta = 0;

                if let Some(jigsaw_piece) = piece.as_any().downcast_ref::<crate::generation::structure::structures::jigsaw::PoolElementStructurePiece>() {
                    // Java only adds to rigids if projection is RIGID
                    if jigsaw_piece.projection == crate::generation::structure::structures::jigsaw::JigsawProjection::Rigid {
                        ground_level_delta = jigsaw_piece.ground_level_delta;
                        any_piece_bounding_box = any_piece_bounding_box.map_or(Some(bounding_box), |mut b| {
                            b.encompass(&bounding_box);
                            Some(b)
                        });

                        beardifier_structures.push(
                            crate::generation::noise::router::density_function::beardifier::BeardifierStructure {
                                bounding_box,
                                terrain_adaptation,
                                ground_level_delta,
                            },
                        );
                    }

                    for j in &jigsaw_piece.junctions {
                        let j_x = j.source_x;
                        let j_z = j.source_z;
                        // Junction bounds filter (match vanilla proximity checks)
                        if j_x > chunk_start_x - 12
                            && j_z > chunk_start_z - 12
                            && j_x < chunk_start_x + 15 + 12
                            && j_z < chunk_start_z + 15 + 12
                        {
                            beardifier_junctions.push(
                                crate::generation::noise::router::density_function::beardifier::BeardifierJunction {
                                    x: j_x,
                                    ground_y: j.source_ground_y,
                                    z: j_z,
                                },
                            );
                            let junction_box = BlockBox::from_pos(BlockPos::new(j_x, j.source_ground_y, j_z));
                            any_piece_bounding_box = any_piece_bounding_box.map_or(Some(junction_box), |mut b| {
                                b.encompass(&junction_box);
                                Some(b)
                            });
                        }
                    }
                } else {
                    any_piece_bounding_box = any_piece_bounding_box.map_or(Some(bounding_box), |mut b| {
                        b.encompass(&bounding_box);
                        Some(b)
                    });

                    beardifier_structures.push(
                        crate::generation::noise::router::density_function::beardifier::BeardifierStructure {
                            bounding_box,
                            terrain_adaptation,
                            ground_level_delta,
                        },
                    );
                }
            }
        }

        let affected_box = any_piece_bounding_box.map(|b| b.expand(24, 24, 24));

        // Passed the newly mapped beardifier structures & junctions arrays independently!
        let mut noise_sampler = ChunkNoiseGenerator::new(
            &generator.base_router.noise,
            &generator.random_config,
            DensityVolume::with_block_step(
                CHUNK_DIM as usize,
                generation_shape.height as usize,
                CHUNK_DIM as usize,
                start_x,
                i32::from(generation_shape.min_y),
                start_z,
            ),
            generation_shape,
            sampler,
            settings.aquifers_enabled,
            settings.ore_veins_enabled,
            beardifier_structures,
            beardifier_junctions,
            affected_box,
        );

        let surface_config = SurfaceHeightSamplerBuilderOptions::new(
            generation_shape.min_y as i32,
            generation_shape.max_y() as i32,
            generation_shape.vertical_cell_block_count() as usize,
        );
        let mut surface_height_estimate_sampler = SurfaceHeightEstimateSampler::generate(
            &generator.base_router.surface_estimator,
            &surface_config,
        );
        self.populate_noise(
            generator,
            &mut noise_sampler,
            &generator.random_config.ore_random_deriver,
            &mut surface_height_estimate_sampler,
        );

        self.stage = StagedChunkEnum::Noise;
    }

    pub(crate) fn step_to_surface(
        &mut self,
        generator: &super::generator::VanillaGenerator,
        surface_biomes: &SurfaceBiomeNeighborhood,
    ) {
        debug_assert_eq!(self.stage, StagedChunkEnum::Noise);
        let generation_shape = &generator.settings.shape;
        let surface_config = SurfaceHeightSamplerBuilderOptions::new(
            generation_shape.min_y as i32,
            generation_shape.max_y() as i32,
            generation_shape.vertical_cell_block_count() as usize,
        );
        let mut surface_height_estimate_sampler = SurfaceHeightEstimateSampler::generate(
            &generator.base_router.surface_estimator,
            &surface_config,
        );

        self.build_surface(
            generator,
            surface_biomes,
            &mut surface_height_estimate_sampler,
        );
        self.stage = StagedChunkEnum::Surface;
    }

    pub fn step_to_carvers(&mut self, generator: &super::generator::VanillaGenerator) {
        debug_assert_eq!(self.stage, StagedChunkEnum::Surface);
        super::carver::carve(self, generator);
        self.freeze_worldgen_heightmaps();

        self.stage = StagedChunkEnum::Carvers;
    }

    pub fn populate_biomes(
        &mut self,
        generator: &super::generator::VanillaGenerator,
        multi_noise_sampler: &mut MultiNoiseSampler,
    ) {
        let base_supplier: &dyn BiomeSupplier = &generator.biome_supplier;
        let blender = Blender::empty();
        let biome_supplier = blender.get_biome_supplier(base_supplier);
        let min_y = self.bottom_y();
        let bottom_section = section_coords::block_to_section(min_y as i32);
        let top_section = section_coords::block_to_section(min_y as i32 + self.height() as i32 - 1);

        let start_block_x = start_block_x(self.x);
        let start_block_z = start_block_z(self.z);

        let start_biome_x = biome_coords::from_block(start_block_x);
        let start_biome_z = biome_coords::from_block(start_block_z);

        let biome_step = biome_coords::to_block(1);
        multi_noise_sampler.fill_volume(DensityVolume::new(
            biome_coords::from_block(CHUNK_DIM as i32) as usize,
            biome_coords::from_block(self.height() as i32) as usize,
            biome_coords::from_block(CHUNK_DIM as i32) as usize,
            start_block_x,
            min_y as i32,
            start_block_z,
            biome_step,
            biome_step,
            biome_step,
        ));

        for i in bottom_section..=top_section {
            let start_block_y = section_coords::section_to_block(i);
            let start_biome_y = biome_coords::from_block(start_block_y);

            let biomes_per_section = biome_coords::from_block(CHUNK_DIM as i32);
            for x in 0..biomes_per_section {
                for y in 0..biomes_per_section {
                    for z in 0..biomes_per_section {
                        let biome = biome_supplier.biome(
                            start_biome_x + x,
                            start_biome_y + y,
                            start_biome_z + z,
                            multi_noise_sampler,
                        );
                        let index = self.local_biome_pos_to_biome_index(
                            x,
                            start_biome_y + y - biome_coords::from_block(min_y as i32),
                            z,
                        );

                        self.flat_biome_map[index] = biome.id;
                    }
                }
            }
        }
    }

    pub fn populate_noise(
        &mut self,
        generator: &super::generator::VanillaGenerator,
        noise_sampler: &mut ChunkNoiseGenerator,
        ore_random_deriver: &XoroshiroSplitter,
        surface_height_estimate_sampler: &mut SurfaceHeightEstimateSampler,
    ) {
        let volume = *noise_sampler.volume();
        let densities = noise_sampler.sample_density();

        for z in 0..volume.size_z {
            let block_z = volume.block_z(z);
            for x in 0..volume.size_x {
                let block_x = volume.block_x(x);
                for y in (0..volume.size_y).rev() {
                    let block_y = volume.block_y(y);
                    let index = volume.index_unchecked(x, y, z);
                    let block_state = noise_sampler
                        .sample_block_state(
                            ore_random_deriver,
                            &Vector3::new(block_x, block_y, block_z),
                            densities.density[index],
                            densities.vein_sample(index).as_ref(),
                            surface_height_estimate_sampler,
                        )
                        .unwrap_or(generator.default_block);
                    // Noise is the first stage to place blocks, so air is already there.
                    if block_state.id != BlockStateId::AIR {
                        self.set_block_state(block_x, block_y, block_z, block_state);
                    }
                }
            }
        }
    }

    pub fn spawn_mobs<T: GenerationCache>(cache: &mut T, block_registry: &dyn WorldPortalExt) {
        let chunk = cache.get_center_chunk();
        if chunk.stage >= StagedChunkEnum::Spawn {
            return;
        }
        debug_assert_eq!(chunk.stage, StagedChunkEnum::Lighting);

        let biome = chunk.get_terrain_gen_biome(
            section_to_block(chunk.x),
            chunk.bottom_y() as i32 + chunk.height() as i32 - 1,
            section_to_block(chunk.z),
        );
        let x = chunk.x;
        let z = chunk.z;

        block_registry.spawn_mobs_for_chunk_generation(cache, biome, x, z);

        let entities = cache
            .get_center_chunk_mut()
            .take_pending_structure_entities();
        block_registry.spawn_structure_entities(entities);

        cache.get_center_chunk_mut().stage = StagedChunkEnum::Spawn;
    }

    #[must_use]
    pub fn get_terrain_gen_biome_id(&self, x: i32, y: i32, z: i32) -> u8 {
        let biome_pos = self.get_terrain_gen_biome_pos(x, y, z);

        self.get_biome_id(biome_pos.x, biome_pos.y, biome_pos.z)
    }

    #[must_use]
    pub(crate) fn get_terrain_gen_biome_pos(&self, x: i32, y: i32, z: i32) -> Vector3<i32> {
        biome::get_biome_blend(
            self.bottom_y(),
            self.height(),
            self.biome_mixer_seed,
            x,
            y,
            z,
        )
    }

    pub(crate) fn get_terrain_gen_biome_id_from_neighborhood(
        &self,
        surface_biomes: &SurfaceBiomeNeighborhood,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<u8> {
        let biome_pos = self.get_terrain_gen_biome_pos(x, y, z);

        if biome_pos.x >> 2 == self.x && biome_pos.z >> 2 == self.z {
            return Some(self.get_biome_id(biome_pos.x, biome_pos.y, biome_pos.z));
        }

        surface_biomes.get_biome_id(biome_pos.x, biome_pos.y, biome_pos.z)
    }

    #[must_use]
    pub fn get_terrain_gen_biome(&self, x: i32, y: i32, z: i32) -> &'static Biome {
        Biome::from_id(self.get_terrain_gen_biome_id(x, y, z)).unwrap_or(&Biome::PLAINS)
    }

    #[expect(clippy::too_many_lines)]
    #[expect(
        clippy::panic,
        reason = "surface scheduling guarantees a complete 3x3 biome neighborhood"
    )]
    pub(crate) fn build_surface(
        &mut self,
        generator: &super::generator::VanillaGenerator,
        surface_biomes: &SurfaceBiomeNeighborhood,
        surface_height_estimate_sampler: &mut SurfaceHeightEstimateSampler,
    ) {
        let start_x = chunk_pos::start_block_x(self.x);
        let start_z = chunk_pos::start_block_z(self.z);
        let min_y = self.bottom_y();

        let settings = generator.settings;
        let random_config = &generator.random_config;
        let terrain_cache = &generator.terrain_cache;

        let random = &random_config.base_random_deriver;
        let mut context = MaterialRuleContext::new(
            self.generation_bottom_y(),
            self.generation_height(),
            random,
            &terrain_cache.terrain_builder,
            &terrain_cache.surface_noise,
            &terrain_cache.secondary_noise,
            settings.sea_level,
        );
        for local_x in 0..16 {
            for local_z in 0..16 {
                let x = start_x + local_x;
                let z = start_z + local_z;

                let top_block = self.top_block_height_exclusive(local_x, local_z);

                let biome_y = if settings.legacy_random_source {
                    0
                } else {
                    top_block
                };

                let Some(this_biome) =
                    self.get_terrain_gen_biome_id_from_neighborhood(surface_biomes, x, biome_y, z)
                else {
                    panic!("surface biome neighborhood must cover fuzzy biome lookup");
                };
                // The pillar is filled with the default block above the surface, and vanilla keeps
                // scanning from the pre-pillar height, so the pillar itself is never run through
                // the material rules and stays stone instead of being banded like the terrain.
                if this_biome == Biome::ERODED_BADLANDS {
                    terrain_cache
                        .terrain_builder
                        .place_badlands_pillar(self, x, z, top_block);
                }

                context.init_horizontal(x, z);

                let mut stone_depth_above = 0;
                let mut min = i32::MAX;
                let mut fluid_height = i32::MIN;
                for y in (min_y as i32..top_block).rev() {
                    let pos = Vector3::new(x, y, z);
                    let state = self.get_block_state(&pos).to_state();
                    if state.is_air() {
                        stone_depth_above = 0;
                        fluid_height = i32::MIN;
                        continue;
                    }
                    if state.is_liquid() {
                        if fluid_height == i32::MIN {
                            fluid_height = y + 1;
                        }
                        continue;
                    }
                    if min >= y {
                        let shift = min_y << 4;
                        min = shift as i32;

                        for search_y in ((min_y as i32 - 1)..y).rev() {
                            if search_y < min_y as i32 {
                                min = search_y + 1;
                                break;
                            }

                            let block_id = self
                                .get_block_state(&Vector3::new(local_x, search_y, local_z))
                                .to_block_id();

                            if !(block_id != AIR_BLOCK
                                && block_id != WATER_BLOCK
                                && block_id != LAVA_BLOCK)
                            {
                                min = search_y + 1;
                                break;
                            }
                        }
                    }

                    stone_depth_above += 1;
                    let stone_depth_below = y - min + 1;
                    context.init_vertical(stone_depth_above, stone_depth_below, y, fluid_height);

                    if state.id == self.default_block.id {
                        let Some(biome_id) = self.get_terrain_gen_biome_id_from_neighborhood(
                            surface_biomes,
                            context.block_pos_x,
                            context.block_pos_y,
                            context.block_pos_z,
                        ) else {
                            panic!("surface biome neighborhood must cover fuzzy biome lookup");
                        };
                        context.biome = Biome::from_id(biome_id).unwrap_or(&Biome::PLAINS);
                        let new_state = try_apply_material_rule(
                            generator.surface_rule,
                            self,
                            &mut context,
                            surface_height_estimate_sampler,
                        );

                        if let Some(state) = new_state {
                            self.set_block_state(x, y, z, state);
                        }
                    }
                }
                if this_biome == Biome::FROZEN_OCEAN || this_biome == Biome::DEEP_FROZEN_OCEAN {
                    let surface_estimate =
                        estimate_surface_height(&mut context, surface_height_estimate_sampler);

                    terrain_cache.terrain_builder.place_iceberg(
                        self,
                        Biome::from_id(this_biome).unwrap_or(&Biome::PLAINS),
                        x,
                        z,
                        surface_estimate,
                        top_block,
                        settings.sea_level,
                        &random_config.base_random_deriver,
                    );
                }
            }
        }
    }

    pub fn generate_features_and_structure<T: GenerationCache>(
        cache: &mut T,
        block_registry: &dyn WorldPortalExt,
        random_config: &GlobalRandomConfig,
    ) {
        cache.get_center_chunk_mut().freeze_worldgen_heightmaps();
        let (center_x, center_z, min_y, generation_min_y, generation_height) = {
            let chunk = cache.get_center_chunk();
            (
                chunk.x,
                chunk.z,
                chunk.bottom_y() as i32,
                chunk.generation_bottom_y(),
                chunk.generation_height(),
            )
        };

        // Vanilla gathers every biome stored in the 3x3 chunk neighborhood before selecting the
        // globally ordered feature set.
        let mut possible_biomes = Vec::new();
        for chunk_x in center_x - 1..=center_x + 1 {
            for chunk_z in center_z - 1..=center_z + 1 {
                if let Some(chunk) = cache.get_chunk(chunk_x, chunk_z) {
                    for &biome_id in &chunk.flat_biome_map {
                        if !possible_biomes.contains(&biome_id) {
                            possible_biomes.push(biome_id);
                        }
                    }
                }
            }
        }

        let start_block_x = chunk_pos::start_block_x(center_x);
        let start_block_z = chunk_pos::start_block_z(center_z);
        let origin_pos = BlockPos::new(start_block_x, min_y, start_block_z);

        let population_seed =
            WorldgenRandom::get_population_seed(random_config.seed, start_block_x, start_block_z);

        for step in 0..11 {
            Self::generate_structure_step(
                cache,
                block_registry,
                step,
                population_seed,
                random_config.seed as i64,
            );

            for (global_index, feature_enum) in select_features(&possible_biomes, step) {
                if let Some(feature) = PLACED_FEATURES.get(&feature_enum) {
                    let decorator_seed =
                        get_decorator_seed(population_seed, global_index as u64, step as u64);
                    let mut random =
                        RandomGenerator::Worldgen(WorldgenRandom::from_seed(decorator_seed));

                    feature.generate(
                        cache,
                        block_registry,
                        generation_min_y,
                        generation_height,
                        feature_enum,
                        &mut random,
                        origin_pos,
                    );
                }
            }
        }

        cache.get_center_chunk_mut().stage = StagedChunkEnum::Features;
    }

    fn generate_structure_step<T: GenerationCache>(
        cache: &mut T,
        block_registry: &dyn WorldPortalExt,
        step: usize,
        population_seed: u64,
        world_seed: i64,
    ) {
        // Vanilla places the structures of a step in registry (id) order and seeds each with
        // `setFeatureSeed(decorationSeed, indexInStep, step)`.
        let mut tasks: Vec<(
            StructureKeys,
            Arc<
                std::sync::Mutex<
                    crate::generation::structure::structures::StructurePiecesCollector,
                >,
            >,
        )> = Vec::new();
        {
            let center_chunk = cache.get_center_chunk();
            let center_x = center_chunk.x;
            let center_z = center_chunk.z;

            for (id, instance) in &center_chunk.structure_starts {
                let s = Structure::get(id);
                if s.step.ordinal() != step {
                    continue;
                }

                match instance {
                    StructureInstance::Start(pos) => tasks.push((*id, pos.collector.clone())),
                    StructureInstance::Reference { start, .. } => {
                        let collector_arc = start.collector.clone();
                        if !tasks.iter().any(|t| Arc::ptr_eq(&t.1, &collector_arc)) {
                            tasks.push((*id, collector_arc));
                        }
                    }
                }
            }

            let radius = 8;
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    if dx == 0 && dz == 0 {
                        continue;
                    }

                    let neighbor_x = center_x + dx;
                    let neighbor_z = center_z + dz;

                    if let Some(neighbor) = cache.try_get_proto_chunk(neighbor_x, neighbor_z) {
                        for (id, instance) in &neighbor.structure_starts {
                            let s = Structure::get(id);
                            if s.step.ordinal() != step {
                                continue;
                            }

                            match instance {
                                StructureInstance::Start(pos) => {
                                    let start_x = chunk_pos::start_block_x(center_x);
                                    let start_z = chunk_pos::start_block_z(center_z);
                                    let end_x = start_x + 15;
                                    let end_z = start_z + 15;

                                    if pos
                                        .get_bounding_box()
                                        .intersects_raw_xz(start_x, start_z, end_x, end_z)
                                    {
                                        let collector_arc = pos.collector.clone();
                                        if !tasks.iter().any(|t| Arc::ptr_eq(&t.1, &collector_arc))
                                        {
                                            tasks.push((*id, collector_arc));
                                        }
                                    }
                                }
                                StructureInstance::Reference { start, .. } => {
                                    let collector_arc = start.collector.clone();
                                    if !tasks.iter().any(|t| Arc::ptr_eq(&t.1, &collector_arc)) {
                                        tasks.push((*id, collector_arc));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        tasks.sort_by_key(|(key, _)| key.to_name());

        for (key, collector_arc) in &tasks {
            let index_in_step = STRUCTURES_PER_STEP[step]
                .iter()
                .position(|registered| registered == key)
                .unwrap_or(0);
            let decorator_seed =
                get_decorator_seed(population_seed, index_in_step as u64, step as u64);
            let mut random = RandomGenerator::Worldgen(WorldgenRandom::from_seed(decorator_seed));
            let mut collector = collector_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            collector.generate_in_chunk(cache, block_registry, &mut random, world_seed);
        }
    }

    /// Returns every biome allowed by at least one structure in the set.
    #[must_use]
    pub fn get_allowed_biomes(set: &StructureSet) -> Vec<u16> {
        let mut allowed_biomes = Vec::new();
        for entry in set.structures {
            let structure = Structure::get(&entry.structure);
            if let Some(biomes) = get_tag_ids(
                RegistryKey::WorldgenBiome,
                structure
                    .biomes
                    .strip_prefix('#')
                    .unwrap_or(structure.biomes),
            ) {
                allowed_biomes.extend_from_slice(biomes);
            }
        }
        allowed_biomes
    }

    /// Returns the deterministic weighted fallback order for structures in a set.
    fn weighted_structure_order(
        entries: &[WeightedEntry],
        seed: u64,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Vec<WeightedEntry> {
        let mut candidates = entries.to_vec();
        let large_feature_seed = get_large_feature_seed(seed, chunk_x, chunk_z);
        let mut random = LegacyRand::from_seed(large_feature_seed);
        let mut total_weight: u32 = candidates.iter().map(|entry| entry.weight).sum();
        let mut ordered = Vec::with_capacity(candidates.len());

        while !candidates.is_empty() {
            let mut roll = random.next_bounded_i32(total_weight as i32);
            let mut selected_idx = 0;

            for (index, entry) in candidates.iter().enumerate() {
                roll -= entry.weight as i32;
                if roll < 0 {
                    selected_idx = index;
                    break;
                }
            }

            let selected = candidates.remove(selected_idx);
            total_weight -= selected.weight;
            ordered.push(selected);
        }

        ordered
    }

    /// Creates the structure starts owned by this chunk.
    pub fn set_structure_starts(&mut self, generator: &super::generator::VanillaGenerator) {
        debug_assert_eq!(self.stage, StagedChunkEnum::Biomes);
        let random_config = &generator.random_config;
        let settings = generator.settings;
        let global_cache = &generator.global_structure_cache;
        let calculator = &generator.structure_calculator;

        let seed = random_config.seed;

        let mut height_sampler =
            crate::generation::structure::height_sampler::NoiseHeightSampler::new(generator);

        for (i, set) in StructureSet::ALL.iter().enumerate() {
            if !generator.enabled_structure_sets.contains(&i) {
                continue;
            }

            if !should_generate_structure(&set.placement, calculator, self.x, self.z, global_cache)
            {
                continue;
            }

            if set.structures.len() == 1 {
                if let Some(entry) = set.structures.first() {
                    self.try_set_structure_start(
                        global_cache,
                        settings.sea_level,
                        entry,
                        generator,
                        &mut height_sampler,
                    );
                }
                continue;
            }

            for entry in Self::weighted_structure_order(set.structures, seed, self.x, self.z) {
                if self.try_set_structure_start(
                    global_cache,
                    settings.sea_level,
                    &entry,
                    generator,
                    &mut height_sampler,
                ) {
                    break;
                }
            }
        }
        self.stage = StagedChunkEnum::StructureStart;
    }

    /// Attempts to create and store the selected structure start in this chunk.
    fn try_set_structure_start(
        &mut self,
        global_cache: &GlobalStructureCache,
        sea_level: i32,
        entry: &WeightedEntry,
        generator: &super::generator::VanillaGenerator,
        height_sampler: &mut dyn crate::generation::structure::structures::HeightSampler,
    ) -> bool {
        if entry.structure == StructureKeys::Monument {
            let mut sampler = MultiNoiseSampler::generate(&generator.base_router.multi_noise);
            let center_x = chunk_pos::get_center_x(self.x);
            let center_z = chunk_pos::get_center_z(self.z);
            let start_y = height_sampler.estimate_ocean_floor_height(center_x, center_z);
            if !crate::generation::structure::structures::ocean_monument::has_valid_biomes(
                &generator.biome_supplier,
                &mut sampler,
                self.x,
                self.z,
                sea_level,
                start_y,
            ) {
                return false;
            }
        }

        let chunk_x = self.x;
        let chunk_z = self.z;
        let position =
            global_cache.get_or_compute_structure_start(entry.structure, chunk_x, chunk_z, || {
                let structure = Structure::get(&entry.structure);
                try_generate_structure(
                    &entry.structure,
                    structure,
                    generator.random_config.seed as i64,
                    self,
                    sea_level,
                    Some(height_sampler),
                )
            });

        if let Some(pos) = position {
            self.structure_starts
                .insert(entry.structure, StructureInstance::Start(pos));
            return true;
        }
        false
    }

    /// Adds references to nearby structure starts that intersect this chunk.
    #[expect(clippy::too_many_lines)]
    pub fn set_structure_references(&mut self, generator: &super::generator::VanillaGenerator) {
        debug_assert_eq!(self.stage, StagedChunkEnum::StructureStart);
        let random_config = &generator.random_config;
        let settings = generator.settings;
        let noise_router = &generator.base_router;
        let global_cache = &generator.global_structure_cache;
        let calculator = &generator.structure_calculator;

        let start_x = chunk_pos::start_block_x(self.x);
        let start_z = chunk_pos::start_block_z(self.z);
        let end_x = start_x + 15;
        let end_z = start_z + 15;

        let seed = random_config.seed as i64;

        let base_supplier: &dyn BiomeSupplier = &generator.biome_supplier;
        let blender = Blender::empty();
        let biome_supplier = blender.get_biome_supplier(base_supplier);
        let mut multi_noise_sampler = MultiNoiseSampler::generate(&noise_router.multi_noise);

        let mut height_sampler =
            crate::generation::structure::height_sampler::NoiseHeightSampler::new(generator);

        let mut references = Vec::new();
        // Constant across every chunk in the dimension, so hoist it out of the loop
        // and out of the (cached) structure-start computation below.
        // Matches vanilla WorldGenerationContext:
        // minY = Math.max(heightAccessor.getMinY(), generator.getMinY())
        // height = Math.min(heightAccessor.getHeight(), generator.getGenDepth())
        let chunk_min_y = (self.generation_bottom_y() as i32).max(self.bottom_y() as i32);
        let chunk_height = self.generation_height().min(self.height());

        for (set_index, set) in StructureSet::ALL.iter().enumerate() {
            if !generator.enabled_structure_sets.contains(&set_index) {
                continue;
            }

            let mut candidate_chunks = Vec::new();

            match &set.placement.placement_type {
                StructurePlacementType::RandomSpread(spread) => {
                    let region_x = pumpkin_util::math::floor_div(self.x, spread.spacing);
                    let region_z = pumpkin_util::math::floor_div(self.z, spread.spacing);

                    for rx in (region_x - 1)..=(region_x + 1) {
                        for rz in (region_z - 1)..=(region_z + 1) {
                            candidate_chunks.push(
                                crate::generation::structure::placement::get_structure_chunk_in_region(
                                    spread,
                                    seed,
                                    rx,
                                    rz,
                                    set.placement.salt,
                                )
                            );
                        }
                    }
                }
                StructurePlacementType::ConcentricRings(_) => {
                    for &(cx, cz) in global_cache.get_stronghold_chunks() {
                        if (cx - self.x).abs() <= 8 && (cz - self.z).abs() <= 8 {
                            candidate_chunks.push((cx, cz));
                        }
                    }
                }
            }

            for (candidate_chunk_x, candidate_chunk_z) in candidate_chunks {
                if !should_generate_structure(
                    &set.placement,
                    calculator,
                    candidate_chunk_x,
                    candidate_chunk_z,
                    global_cache,
                ) {
                    continue;
                }

                if (candidate_chunk_x - self.x).abs() <= 8
                    && (candidate_chunk_z - self.z).abs() <= 8
                {
                    let entries = if set.structures.len() == 1 {
                        set.structures.to_vec()
                    } else {
                        Self::weighted_structure_order(
                            set.structures,
                            random_config.seed,
                            candidate_chunk_x,
                            candidate_chunk_z,
                        )
                    };

                    for entry in entries {
                        let structure = Structure::get(&entry.structure);

                        // A structure's placement depends only on its start chunk and the
                        // world seed, so cache it: otherwise every surrounding chunk whose
                        // references overlap it would re-run the (expensive) jigsaw
                        // expansion. `context` is only built on a cache miss.
                        let start_data = global_cache.get_or_compute_structure_start(
                            entry.structure,
                            candidate_chunk_x,
                            candidate_chunk_z,
                            || {
                                let context = StructureGeneratorContext {
                                    seed,
                                    chunk_x: candidate_chunk_x,
                                    chunk_z: candidate_chunk_z,
                                    random: create_chunk_random(
                                        seed,
                                        candidate_chunk_x,
                                        candidate_chunk_z,
                                    ),
                                    sea_level: settings.sea_level,
                                    min_y: chunk_min_y,
                                    height: chunk_height,
                                    height_sampler: Some(&mut height_sampler),
                                    structure_key: Some(entry.structure),
                                };
                                lazily_generate_structure(
                                    &entry.structure,
                                    structure,
                                    context,
                                    &biome_supplier,
                                    &mut multi_noise_sampler,
                                )
                            },
                        );

                        // The candidate chunk owns the first entry of the set whose start generates
                        // (`createStructures`), and this chunk references that start when its box
                        // reaches us. Vanilla's `StructureStart.getBoundingBox()` inflates the pieces
                        // box by 12 for terrain-adapted structures (`Structure.adjustBoundingBox`), so
                        // chunks in that skirt reference the structure and the Beardifier reaches them.
                        let Some(start_data) = start_data else {
                            continue;
                        };
                        let terrain_adapted = structure.terrain_adaptation
                            != pumpkin_data::structures::TerrainAdaptation::None;
                        let margin = if terrain_adapted { 12 } else { 0 };
                        if start_data.get_bounding_box().intersects_raw_xz(
                            start_x - margin,
                            start_z - margin,
                            end_x + margin,
                            end_z + margin,
                        ) {
                            references.push((
                                entry.structure,
                                StructureInstance::Reference {
                                    start: start_data,
                                    chunk_x: candidate_chunk_x,
                                    chunk_z: candidate_chunk_z,
                                },
                            ));
                        }
                        break;
                    }
                }
            }
        }

        for (key, instance) in references {
            self.structure_starts.entry(key).or_insert(instance);
        }

        self.stage = StagedChunkEnum::StructureReferences;
    }

    /// The vanilla `structures` compound of this chunk: the starts it owns (without their pieces,
    /// which are regenerated from the seed, so `Children` stays empty) and the chunk positions of
    /// the starts it references, packed like `ChunkPos.asLong`.
    pub(crate) fn structures_tag(&self) -> Option<NbtCompound> {
        if self.structure_starts.is_empty() {
            return None;
        }
        let mut starts = NbtCompound::new();
        let mut references: FxHashMap<StructureKeys, Vec<i64>> = FxHashMap::default();
        for (key, instance) in &self.structure_starts {
            match instance {
                StructureInstance::Start(_) => {
                    let mut start = NbtCompound::new();
                    start.put_string("id", format!("minecraft:{}", key.to_name()));
                    start.put_int("ChunkX", self.x);
                    start.put_int("ChunkZ", self.z);
                    start.put_int("references", 0);
                    start.put_list("Children", Vec::new());
                    starts.put_compound(key.to_name(), start);
                }
                StructureInstance::Reference {
                    chunk_x, chunk_z, ..
                } => {
                    references.entry(*key).or_default().push(
                        (i64::from(*chunk_x) & 0xFFFF_FFFF)
                            | ((i64::from(*chunk_z) & 0xFFFF_FFFF) << 32),
                    );
                }
            }
        }
        let mut references_tag = NbtCompound::new();
        for (key, positions) in references {
            references_tag.put(
                key.to_name(),
                pumpkin_nbt::tag::NbtTag::LongArray(positions),
            );
        }
        let mut structures = NbtCompound::new();
        structures.put_compound("starts", starts);
        structures.put_compound("references", references_tag);
        Some(structures)
    }

    const fn start_cell_x(&self, horizontal_cell_block_count: i32) -> i32 {
        self.start_block_x() / horizontal_cell_block_count
    }

    const fn start_cell_z(&self, horizontal_cell_block_count: i32) -> i32 {
        self.start_block_z() / horizontal_cell_block_count
    }

    const fn start_block_x(&self) -> i32 {
        start_block_x(self.x)
    }

    const fn start_block_z(&self) -> i32 {
        start_block_z(self.z)
    }
}

impl BlockAccessor for ProtoChunk {
    fn get_block(&self, position: &BlockPos) -> &'static Block {
        self.get_block_state(&position.0).to_block()
    }

    fn get_block_state(&self, position: &BlockPos) -> &'static BlockState {
        self.get_block_state(&position.0).to_state()
    }

    fn get_block_state_id(&self, position: &BlockPos) -> BlockStateId {
        self.get_block_state(&position.0)
    }

    fn get_block_and_state(&self, position: &BlockPos) -> (&'static Block, &'static BlockState) {
        let id = self.get_block_state(&position.0);
        BlockState::from_id_with_block(id)
    }
}

impl BlockPlacer for ProtoChunk {
    fn get_block_state(&self, pos: &Vector3<i32>) -> BlockStateId {
        self.get_block_state(pos)
    }

    fn heightmap_height(
        &self,
        heightmap: crate::generation::structure::template::processor::HeightmapType,
        x: i32,
        z: i32,
    ) -> Option<i32> {
        use crate::generation::structure::template::processor::HeightmapType;
        let map = match heightmap {
            HeightmapType::WorldSurfaceWg => HeightMap::WorldSurfaceWg,
            HeightmapType::WorldSurface => HeightMap::WorldSurface,
            HeightmapType::OceanFloorWg => HeightMap::OceanFloorWg,
            HeightmapType::OceanFloor => HeightMap::OceanFloor,
            HeightmapType::MotionBlocking => HeightMap::MotionBlocking,
            HeightmapType::MotionBlockingNoLeaves => HeightMap::MotionBlockingNoLeaves,
        };
        Some(self.get_top_y(&map, x, z))
    }

    fn set_block_state(&mut self, pos: &Vector3<i32>, state: &BlockState) {
        Self::set_block_state(self, pos.x, pos.y, pos.z, state);
    }

    fn add_block_entity(&mut self, nbt: NbtCompound) {
        self.add_block_entity(nbt);
    }
}

impl GenerationCache for ProtoChunk {
    fn get_center_chunk_mut(&mut self) -> &mut ProtoChunk {
        self
    }
    fn get_center_chunk(&self) -> &ProtoChunk {
        self
    }
    fn get_chunk_mut(&mut self, cx: i32, cz: i32) -> Option<&mut ProtoChunk> {
        (cx == self.x && cz == self.z).then_some(self)
    }
    fn get_chunk(&self, cx: i32, cz: i32) -> Option<&ProtoChunk> {
        (cx == self.x && cz == self.z).then_some(self)
    }
    fn try_get_proto_chunk(&self, cx: i32, cz: i32) -> Option<&ProtoChunk> {
        self.get_chunk(cx, cz)
    }
    fn get_block_state(&self, pos: &Vector3<i32>) -> BlockStateId {
        Self::get_block_state(self, pos)
    }
    fn get_fluid_and_fluid_state(&self, _pos: &Vector3<i32>) -> (Fluid, FluidState) {
        (
            Fluid::EMPTY,
            FluidState {
                height: 0.0,
                level: 0,
                is_empty: true,
                blast_resistance: 0.0,
                block_state_id: BlockStateId::AIR,
                is_still: false,
                is_source: false,
                falling: false,
            },
        )
    }
    fn set_block_state(&mut self, pos: &Vector3<i32>, block_state: &BlockState) {
        Self::set_block_state(self, pos.x, pos.y, pos.z, block_state);
    }
    fn add_block_entity(&mut self, _pos: &Vector3<i32>, nbt: NbtCompound) {
        self.add_block_entity(nbt);
    }
    fn top_motion_blocking_block_height_exclusive(&self, x: i32, z: i32) -> i32 {
        Self::top_motion_blocking_block_height_exclusive(self, x, z)
    }
    fn top_motion_blocking_block_no_leaves_height_exclusive(&self, x: i32, z: i32) -> i32 {
        Self::top_motion_blocking_block_no_leaves_height_exclusive(self, x, z)
    }
    fn get_top_y(&self, heightmap: &HeightMap, x: i32, z: i32) -> i32 {
        Self::get_top_y(self, heightmap, x, z)
    }
    fn top_block_height_exclusive(&self, x: i32, z: i32) -> i32 {
        Self::top_block_height_exclusive(self, x, z)
    }
    fn ocean_floor_height_exclusive(&self, x: i32, z: i32) -> i32 {
        Self::ocean_floor_height_exclusive(self, x, z)
    }
    fn is_air(&self, local_pos: &Vector3<i32>) -> bool {
        self.is_air(local_pos)
    }
    fn get_biome_for_terrain_gen(&self, x: i32, y: i32, z: i32) -> &'static Biome {
        let biome_pos = self.get_terrain_gen_biome_pos(x, y, z);
        Self::get_biome(self, biome_pos.x, biome_pos.y, biome_pos.z)
    }
    fn get_blending_data(
        &self,
        _cx: i32,
        _cz: i32,
    ) -> Option<&crate::generation::blender::blending_data::BlendingData> {
        None
    }
    fn schedule_fluid_tick(&mut self, x: i32, y: i32, z: i32, fluid: &'static Fluid) {
        Self::schedule_fluid_tick(self, x, y, z, fluid);
    }
    fn get_sea_level(&self) -> i32 {
        Self::get_sea_level(self)
    }
}
