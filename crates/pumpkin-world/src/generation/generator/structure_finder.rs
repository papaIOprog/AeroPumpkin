use pumpkin_data::structures::{
    RandomSpreadStructurePlacement, Structure, StructureKeys, StructurePlacement,
    StructurePlacementCalculator, StructurePlacementType, StructureSet,
};
use pumpkin_util::math::{floor_div, position::BlockPos};

use crate::{
    biome::BiomeSupplier,
    generation::{
        noise::router::multi_noise_sampler::MultiNoiseSampler,
        structure::{
            height_sampler::NoiseHeightSampler,
            lazily_generate_structure,
            placement::{
                GlobalStructureCache, StrongholdLayout, get_structure_chunk_in_region,
                should_generate_structure,
            },
            structures::{StructureGeneratorContext, create_chunk_random},
        },
    },
};

use super::{VanillaGenerator, WorldGenerator};

/// A located structure: vanilla `getLocatePos` and the squared distance to the search origin.
struct FoundStructure<T> {
    pos: BlockPos,
    distance_sq: f64,
    found: T,
}

/// Result of [`find_nearest_map_structure`].
#[derive(Debug, Clone)]
pub enum StructureSearch {
    Found(BlockPos, StructureKeys),
    NotFound,
    Pending,
}

/// Vanilla `StructurePlacement.getLocatePos`: the chunk's corner plus the placement's
/// `locate_offset`, at y 0.
const fn locate_pos(chunk_x: i32, chunk_z: i32, placement: &StructurePlacement) -> BlockPos {
    BlockPos::new(
        (chunk_x << 4) + placement.locate_offset[0],
        0,
        (chunk_z << 4) + placement.locate_offset[1],
    )
}

fn dist_sq(origin: &BlockPos, pos: &BlockPos) -> f64 {
    let dx = f64::from(pos.0.x - origin.0.x);
    let dy = f64::from(pos.0.y - origin.0.y);
    let dz = f64::from(pos.0.z - origin.0.z);
    dx * dx + dy * dy + dz * dz
}

/// Vanilla `findNearestMapStructure`: the nearest stronghold ring, or the first random-spread
/// candidate of the first searched ring that generates a start, whichever is closer.
///
/// Candidates of a random spread are only *possible* sites: the biome at one can reject every
/// structure in the set, so each candidate's start is generated like `getStructureGeneratingAt`
/// does. Explorer maps and eyes of ender rely on this as much as `/locate`.
/// Returns [`StructureSearch::Pending`] while the stronghold positions are still
/// being computed, so the caller can retry instead of reporting a wrong result.
#[must_use]
pub fn find_nearest_map_structure(
    origin: BlockPos,
    structures: &[StructureKeys],
    max_search_radius: i32,
    generator: &WorldGenerator,
) -> StructureSearch {
    let WorldGenerator::Noise(noise_generator) = generator else {
        return StructureSearch::NotFound;
    };
    let world_seed = noise_generator.random_config.seed as i64;
    let global_cache = &noise_generator.global_structure_cache;

    // Vanilla groups the structures by their placement.
    let mut sets: Vec<(&'static StructureSet, Vec<StructureKeys>)> = Vec::new();
    for &key in structures {
        let Some(set) = StructureSet::ALL
            .iter()
            .find(|set| set.structures.iter().any(|entry| entry.structure == key))
        else {
            return StructureSearch::NotFound;
        };
        match sets.iter_mut().find(|(known, _)| std::ptr::eq(*known, set)) {
            Some((_, keys)) => keys.push(key),
            None => sets.push((set, vec![key])),
        }
    }

    let mut best: Option<FoundStructure<StructureKeys>> = None;
    for (set, keys) in &sets {
        if let StructurePlacementType::ConcentricRings(_) = &set.placement.placement_type {
            match nearest_ring_position(origin, &set.placement, global_cache) {
                ConcentricSearch::Pending => return StructureSearch::Pending,
                ConcentricSearch::Done(Some(found))
                    if best
                        .as_ref()
                        .is_none_or(|b| found.distance_sq < b.distance_sq) =>
                {
                    best = Some(FoundStructure {
                        pos: found.pos,
                        distance_sq: found.distance_sq,
                        found: keys[0],
                    });
                }
                ConcentricSearch::Done(_) => {}
            }
        }
    }

    let calculator = &noise_generator.structure_calculator;
    for radius in 0..=max_search_radius {
        let mut hit = false;
        for (set, keys) in &sets {
            let StructurePlacementType::RandomSpread(spread) = &set.placement.placement_type else {
                continue;
            };
            if let Some(found) = first_start_at_radius(
                origin,
                radius,
                &set.placement,
                spread,
                keys,
                world_seed,
                calculator,
                noise_generator,
            ) && best
                .as_ref()
                .is_none_or(|b| found.distance_sq < b.distance_sq)
            {
                best = Some(found);
                hit = true;
            }
        }
        if hit {
            break;
        }
    }

    best.map_or(StructureSearch::NotFound, |found| {
        StructureSearch::Found(found.pos, found.found)
    })
}

/// The nearest stronghold ring position, measured from the chunk centres like vanilla.
fn nearest_ring_position(
    origin: BlockPos,
    placement: &StructurePlacement,
    global_cache: &GlobalStructureCache,
) -> ConcentricSearch {
    // No block, callers run in server tasks and the tick, which shutdown waits on
    let strongholds = match global_cache.try_get_stronghold_chunks() {
        StrongholdLayout::Ready(strongholds) => strongholds,
        StrongholdLayout::Pending => return ConcentricSearch::Pending,
        StrongholdLayout::Failed => return ConcentricSearch::Done(None),
    };

    strongholds
        .iter()
        .map(|&(cx, cz)| {
            let center = BlockPos::new((cx << 4) + 8, 32, (cz << 4) + 8);
            FoundStructure {
                pos: locate_pos(cx, cz, placement),
                distance_sq: dist_sq(&origin, &center),
                found: (),
            }
        })
        .min_by(|a, b| a.distance_sq.total_cmp(&b.distance_sq))
        .map_or(ConcentricSearch::Done(None), |found| {
            ConcentricSearch::Done(Some(found))
        })
}

/// Outcome of a stronghold lookup: the ring positions may still be computing.
enum ConcentricSearch {
    Pending,
    Done(Option<FoundStructure<()>>),
}

/// Vanilla `getNearestGeneratedStructure` for one radius: the ring's edge is scanned x first and
/// z second, and the first candidate that generates one of `keys` wins, whatever its distance.
#[expect(clippy::too_many_arguments)]
fn first_start_at_radius(
    origin: BlockPos,
    radius: i32,
    placement: &StructurePlacement,
    spread: &RandomSpreadStructurePlacement,
    keys: &[StructureKeys],
    world_seed: i64,
    calculator: &StructurePlacementCalculator,
    generator: &VanillaGenerator,
) -> Option<FoundStructure<StructureKeys>> {
    let chunk_origin_x = origin.0.x >> 4;
    let chunk_origin_z = origin.0.z >> 4;

    for x in -radius..=radius {
        let x_edge = x == -radius || x == radius;
        for z in -radius..=radius {
            if !(x_edge || z == -radius || z == radius) {
                continue;
            }

            // `getPotentialStructureChunk` of the chunk `spacing` chunks out in that direction.
            let region_x = floor_div(chunk_origin_x + spread.spacing * x, spread.spacing);
            let region_z = floor_div(chunk_origin_z + spread.spacing * z, spread.spacing);
            let (chunk_x, chunk_z) = get_structure_chunk_in_region(
                spread,
                world_seed,
                region_x,
                region_z,
                placement.salt,
            );
            if !should_generate_structure(
                placement,
                calculator,
                chunk_x,
                chunk_z,
                &generator.global_structure_cache,
            ) {
                continue;
            }
            for &key in keys {
                // The start is cached for generation, so it has to be placed exactly as
                // `set_structure_references` does.
                let start = generator
                    .global_structure_cache
                    .get_or_compute_structure_start(key, chunk_x, chunk_z, || {
                        let settings = generator.settings;
                        let mut height_sampler = NoiseHeightSampler::new(generator);
                        let mut biome_sampler =
                            MultiNoiseSampler::generate(&generator.base_router.multi_noise);
                        let biome_supplier: &dyn BiomeSupplier = &generator.biome_supplier;
                        let context = StructureGeneratorContext {
                            seed: world_seed,
                            chunk_x,
                            chunk_z,
                            random: create_chunk_random(world_seed, chunk_x, chunk_z),
                            sea_level: settings.sea_level,
                            min_y: (settings.shape.min_y as i32).max(generator.dimension.min_y),
                            height: settings.shape.height.min(generator.dimension.height as u16),
                            height_sampler: Some(&mut height_sampler),
                            structure_key: Some(key),
                        };
                        lazily_generate_structure(
                            &key,
                            Structure::get(&key),
                            context,
                            biome_supplier,
                            &mut biome_sampler,
                        )
                    });
                if start.is_some() {
                    let pos = locate_pos(chunk_x, chunk_z, placement);
                    return Some(FoundStructure {
                        distance_sq: dist_sq(&origin, &pos),
                        pos,
                        found: key,
                    });
                }
            }
        }
    }

    None
}
