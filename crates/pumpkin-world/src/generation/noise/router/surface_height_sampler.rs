use pumpkin_data::noise_router::WrapperType;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashMap;

use crate::generation::{biome_coords, positions::chunk_pos};

use super::{
    chunk_density_function::{Cache, ChunkSpecificNoiseFunctionComponent},
    chunk_noise_router::ChunkNoiseFunctionComponent,
    density_function::{NoiseFunctionComponentRange, PassThrough},
    proto_noise_router::{
        BEARDIFIER_ZERO_CONSTANT, ProtoNoiseFunctionComponent, ProtoSurfaceEstimator,
    },
};

/// `NoiseChunk`'s preliminary surface level: the highest noise cell whose
/// `initial_density_without_jaggedness` exceeds this.
const PRELIMINARY_SURFACE_DENSITY: f32 = 0.390625;

pub struct SurfaceHeightSamplerBuilderOptions {
    // Minimum y level to check
    minimum_y: i32,
    // Maximum y level to check: the first cell scanned, the world top
    maximum_y: i32,
    // Height of one noise cell in blocks
    cell_height: usize,
}

impl SurfaceHeightSamplerBuilderOptions {
    #[must_use]
    pub const fn new(minimum_y: i32, maximum_y: i32, cell_height: usize) -> Self {
        Self {
            minimum_y,
            maximum_y,
            cell_height,
        }
    }
}

pub struct SurfaceHeightEstimateSampler<'a> {
    minimum_y: i32,
    maximum_y: i32,
    cell_height: usize,

    component_stack: Box<[ChunkNoiseFunctionComponent<'a>]>,

    // TODO: Can this be a flat map? I think the aquifer sampler samples outside of the chunk
    cache: FxHashMap<u64, i32>,
}

impl<'a> SurfaceHeightEstimateSampler<'a> {
    /// `NoiseChunk.preliminarySurfaceLevel`: the surface of the column `block_x`,
    /// `block_z` lies in, as the y of its highest solid noise cell; `i32::MAX`
    /// when the column holds nothing solid.
    pub fn estimate_height(&mut self, block_x: i32, block_z: i32) -> i32 {
        // Sampled per biome cell, as vanilla quantizes the column.
        let biome_aligned_x = biome_coords::to_block(biome_coords::from_block(block_x));
        let biome_aligned_z = biome_coords::to_block(biome_coords::from_block(block_z));

        let packed_column = chunk_pos::packed(biome_aligned_x as u64, biome_aligned_z as u64);
        if let Some(&estimate) = self.cache.get(&packed_column) {
            return estimate;
        }

        let estimate = self.calculate_height_estimate(biome_aligned_x, biome_aligned_z);
        self.cache.insert(packed_column, estimate);
        estimate
    }

    /// `NoiseChunk.computePreliminarySurfaceLevel`: from the world top, step
    /// down one noise cell at a time and return the first whose density
    /// exceeds [`PRELIMINARY_SURFACE_DENSITY`]; `i32::MAX` when none does.
    fn calculate_height_estimate(&mut self, aligned_x: i32, aligned_z: i32) -> i32 {
        let cell_height = self.cell_height as i32;
        let mut y = self.maximum_y;
        while y >= self.minimum_y {
            let density = ChunkNoiseFunctionComponent::sample_from_stack(
                &mut self.component_stack,
                &Vector3::new(aligned_x, y, aligned_z),
            );
            if density > PRELIMINARY_SURFACE_DENSITY {
                return y;
            }
            y -= cell_height;
        }
        i32::MAX
    }

    #[must_use]
    pub fn generate(
        base: &'a ProtoSurfaceEstimator,
        build_options: &SurfaceHeightSamplerBuilderOptions,
    ) -> Self {
        // TODO: It seems kind of wasteful to iter over all components (even those we dont need
        // because they're for chunk population), but this is the best I've got for now.
        // (Should we traverse the functions and update the indices?)
        let mut component_stack =
            Vec::<ChunkNoiseFunctionComponent>::with_capacity(base.full_component_stack.len());
        for base_component in &base.full_component_stack {
            let chunk_component = match base_component {
                ProtoNoiseFunctionComponent::Dependent(dependent) => {
                    ChunkNoiseFunctionComponent::Dependent(dependent)
                }
                ProtoNoiseFunctionComponent::Independent(independent) => {
                    ChunkNoiseFunctionComponent::Independent(independent)
                }
                ProtoNoiseFunctionComponent::PassThrough(pass_through) => {
                    ChunkNoiseFunctionComponent::PassThrough(pass_through.clone())
                }
                ProtoNoiseFunctionComponent::Beardifier(_) => {
                    ChunkNoiseFunctionComponent::Independent(&BEARDIFIER_ZERO_CONSTANT)
                }
                ProtoNoiseFunctionComponent::Wrapper(wrapper) => {
                    //NOTE: Due to our previous invariant with the proto-function, it is guaranteed
                    // that the wrapped function is already on the stack
                    let min_value = component_stack[wrapper.input_index].min();
                    let max_value = component_stack[wrapper.input_index].max();

                    match wrapper.wrapper_type {
                        WrapperType::Cache => ChunkNoiseFunctionComponent::Chunk(
                            ChunkSpecificNoiseFunctionComponent::Cache(Cache::new(
                                wrapper.input_index,
                                min_value,
                                max_value,
                            )),
                        ),
                        WrapperType::Interpolated { .. } => {
                            ChunkNoiseFunctionComponent::PassThrough(PassThrough::new(
                                wrapper.input_index,
                                min_value,
                                max_value,
                            ))
                        }
                    }
                }
            };
            component_stack.push(chunk_component);
        }

        Self {
            component_stack: component_stack.into_boxed_slice(),

            maximum_y: build_options.maximum_y,
            minimum_y: build_options.minimum_y,
            cell_height: build_options.cell_height,

            cache: FxHashMap::default(),
        }
    }
}
