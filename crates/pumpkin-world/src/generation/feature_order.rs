use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use pumpkin_data::chunk::Biome;
use pumpkin_data::placed_feature::PlacedFeature;

// The order of biomes in these arrays is used by FeatureSorter to break ties between otherwise
// independent features: it is the biome source's `possibleBiomes` order, which is the parameter
// list order (`MultiNoiseBiomeSourceParameterList.Preset`, `TheEndBiomeSource.collectPossibleBiomes`).
const OVERWORLD_BIOMES: &[&Biome] = &[
    &Biome::MUSHROOM_FIELDS,
    &Biome::DEEP_FROZEN_OCEAN,
    &Biome::FROZEN_OCEAN,
    &Biome::DEEP_COLD_OCEAN,
    &Biome::COLD_OCEAN,
    &Biome::DEEP_OCEAN,
    &Biome::OCEAN,
    &Biome::DEEP_LUKEWARM_OCEAN,
    &Biome::LUKEWARM_OCEAN,
    &Biome::WARM_OCEAN,
    &Biome::STONY_SHORE,
    &Biome::SWAMP,
    &Biome::MANGROVE_SWAMP,
    &Biome::SNOWY_SLOPES,
    &Biome::SNOWY_PLAINS,
    &Biome::SNOWY_BEACH,
    &Biome::WINDSWEPT_GRAVELLY_HILLS,
    &Biome::GROVE,
    &Biome::WINDSWEPT_HILLS,
    &Biome::SNOWY_TAIGA,
    &Biome::WINDSWEPT_FOREST,
    &Biome::TAIGA,
    &Biome::PLAINS,
    &Biome::MEADOW,
    &Biome::BEACH,
    &Biome::FOREST,
    &Biome::OLD_GROWTH_SPRUCE_TAIGA,
    &Biome::FLOWER_FOREST,
    &Biome::BIRCH_FOREST,
    &Biome::DARK_FOREST,
    &Biome::SAVANNA_PLATEAU,
    &Biome::SAVANNA,
    &Biome::JUNGLE,
    &Biome::BADLANDS,
    &Biome::DESERT,
    &Biome::WOODED_BADLANDS,
    &Biome::JAGGED_PEAKS,
    &Biome::STONY_PEAKS,
    &Biome::FROZEN_RIVER,
    &Biome::RIVER,
    &Biome::ICE_SPIKES,
    &Biome::OLD_GROWTH_PINE_TAIGA,
    &Biome::SUNFLOWER_PLAINS,
    &Biome::OLD_GROWTH_BIRCH_FOREST,
    &Biome::SPARSE_JUNGLE,
    &Biome::BAMBOO_JUNGLE,
    &Biome::ERODED_BADLANDS,
    &Biome::WINDSWEPT_SAVANNA,
    &Biome::CHERRY_GROVE,
    &Biome::FROZEN_PEAKS,
    &Biome::DRIPSTONE_CAVES,
    &Biome::LUSH_CAVES,
    &Biome::DEEP_DARK,
];

const NETHER_BIOMES: &[&Biome] = &[
    &Biome::NETHER_WASTES,
    &Biome::SOUL_SAND_VALLEY,
    &Biome::CRIMSON_FOREST,
    &Biome::WARPED_FOREST,
    &Biome::BASALT_DELTAS,
];

const END_BIOMES: &[&Biome] = &[
    &Biome::THE_END,
    &Biome::END_HIGHLANDS,
    &Biome::END_MIDLANDS,
    &Biome::SMALL_END_ISLANDS,
    &Biome::END_BARRENS,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FeatureData {
    step: usize,
    encounter_index: usize,
    feature: PlacedFeature,
}

impl Ord for FeatureData {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.step, self.encounter_index, self.feature).cmp(&(
            other.step,
            other.encounter_index,
            other.feature,
        ))
    }
}

impl PartialOrd for FeatureData {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// One dimension's feature order: the biomes it was built from and the features per step.
struct FeatureOrder {
    biome_ids: HashSet<u8>,
    features_per_step: Vec<Vec<PlacedFeature>>,
}

impl FeatureOrder {
    fn new(biomes: &'static [&'static Biome]) -> Self {
        Self {
            biome_ids: biomes.iter().map(|biome| biome.id).collect(),
            features_per_step: sort_features_per_step(biomes),
        }
    }

    fn select(&self, biome_ids: &[u8], step: usize) -> Vec<(usize, PlacedFeature)> {
        let mut selected = HashSet::new();
        for biome_id in biome_ids {
            if !self.biome_ids.contains(biome_id) {
                continue;
            }
            if let Some(features) =
                Biome::from_id(*biome_id).and_then(|biome| biome.features.get(step))
            {
                selected.extend(features.iter().copied());
            }
        }

        self.features_per_step
            .get(step)
            .into_iter()
            .flatten()
            .copied()
            .enumerate()
            .filter(|(_, feature)| selected.contains(feature))
            .collect()
    }
}

static FEATURE_ORDERS: LazyLock<Vec<FeatureOrder>> = LazyLock::new(|| {
    [OVERWORLD_BIOMES, NETHER_BIOMES, END_BIOMES]
        .iter()
        .map(|&biomes| FeatureOrder::new(biomes))
        .collect()
});

pub fn select_features(biome_ids: &[u8], step: usize) -> Vec<(usize, PlacedFeature)> {
    if let Some(order) = FEATURE_ORDERS.iter().find(|order| {
        biome_ids
            .iter()
            .any(|biome_id| order.biome_ids.contains(biome_id))
    }) {
        return order.select(biome_ids, step);
    }

    // Biomes of no vanilla source have no vanilla order to match: sort them by feature.
    let mut selected: Vec<_> = biome_ids
        .iter()
        .filter_map(|biome_id| Biome::from_id(*biome_id))
        .filter_map(|biome| biome.features.get(step))
        .flat_map(|features| features.iter().copied())
        .collect();
    selected.sort_unstable();
    selected.dedup();
    selected.into_iter().enumerate().collect()
}

fn sort_features_per_step(biomes: &[&Biome]) -> Vec<Vec<PlacedFeature>> {
    let mut feature_indices = HashMap::new();
    let mut edges: BTreeMap<FeatureData, BTreeSet<FeatureData>> = BTreeMap::new();
    let mut max_steps = 0;

    for biome in biomes {
        max_steps = max_steps.max(biome.features.len());
        let mut biome_features = Vec::new();

        for (step, features) in biome.features.iter().enumerate() {
            for &feature in *features {
                let next_index = feature_indices.len();
                let encounter_index = *feature_indices.entry(feature).or_insert(next_index);
                let data = FeatureData {
                    step,
                    encounter_index,
                    feature,
                };
                edges.entry(data).or_default();
                biome_features.push(data);
            }
        }

        for pair in biome_features.windows(2) {
            edges.entry(pair[0]).or_default().insert(pair[1]);
        }
    }

    let mut discovered = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    let mut sorted = Vec::with_capacity(edges.len());
    for &feature in edges.keys() {
        visit_feature(feature, &edges, &mut discovered, &mut visiting, &mut sorted);
    }
    sorted.reverse();

    let mut per_step = vec![Vec::new(); max_steps];
    for feature in sorted {
        per_step[feature.step].push(feature.feature);
    }
    per_step
}

fn visit_feature(
    feature: FeatureData,
    edges: &BTreeMap<FeatureData, BTreeSet<FeatureData>>,
    discovered: &mut BTreeSet<FeatureData>,
    visiting: &mut BTreeSet<FeatureData>,
    sorted: &mut Vec<FeatureData>,
) {
    if discovered.contains(&feature) {
        return;
    }
    assert!(
        visiting.insert(feature),
        "feature order cycle contains {feature:?}"
    );
    if let Some(next_features) = edges.get(&feature) {
        for &next in next_features {
            visit_feature(next, edges, discovered, visiting, sorted);
        }
    }
    visiting.remove(&feature);
    discovered.insert(feature);
    sorted.push(feature);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grass_features_are_part_of_vegetal_decoration_step() {
        let step = &FEATURE_ORDERS[0].features_per_step[9];
        assert!(step.contains(&PlacedFeature::PatchGrassSavanna));
        assert!(step.contains(&PlacedFeature::PatchGrassBadlands));
    }

    #[test]
    fn biome_selection_keeps_global_indices_and_order() {
        let selected = select_features(&[Biome::SAVANNA.id, Biome::DESERT.id], 9);
        assert!(selected.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(
            selected
                .iter()
                .any(|(_, feature)| { *feature == PlacedFeature::PatchGrassBadlands })
        );

        let savanna_grass = selected
            .iter()
            .find(|(_, feature)| *feature == PlacedFeature::PatchGrassSavanna)
            .expect("savanna grass must be selected");
        let desert_grass = selected
            .iter()
            .find(|(_, feature)| *feature == PlacedFeature::PatchGrassBadlands)
            .expect("badlands grass must be selected");
        assert_ne!(savanna_grass.0, desert_grass.0);
    }

    #[test]
    fn selection_deduplicates_biomes_from_neighbor_chunks() {
        let once = select_features(&[Biome::DESERT.id], 9);
        let repeated = select_features(&[Biome::DESERT.id, Biome::DESERT.id, Biome::DESERT.id], 9);
        assert_eq!(once, repeated);
    }

    #[test]
    fn nether_features_keep_their_indices_when_another_biome_joins() {
        // Vanilla indexes features over the whole nether biome list, so a feature's seed does
        // not depend on which nether biomes happen to be around the chunk.
        let alone = select_features(&[Biome::NETHER_WASTES.id], 9);
        assert!(!alone.is_empty());
        let with_forest = select_features(&[Biome::NETHER_WASTES.id, Biome::CRIMSON_FOREST.id], 9);
        for (index, feature) in alone {
            assert!(
                with_forest.contains(&(index, feature)),
                "{feature:?} moved from index {index}"
            );
        }
    }
}
