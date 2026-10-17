use std::sync::Arc;

use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, Mirror, Rotation,
    block_properties::blocks_movement,
    structures::{Structure, StructureKeys},
};
use pumpkin_util::{
    HeightMap,
    math::{block_box::BlockBox, position::BlockPos, vector3::Vector3},
    random::{RandomGenerator, RandomImpl},
};

use crate::{
    ProtoChunk,
    generation::{
        positions::chunk_pos::{start_block_x, start_block_z},
        structure::{
            piece::StructurePieceType,
            structures::{
                HeightSampler, StructureGenerator, StructureGeneratorContext, StructurePiece,
                StructurePieceBase, StructurePiecesCollector, StructurePosition, WorldPortalExt,
            },
            template::{
                BlockPlacer, BlockStateResolver, PaletteEntry, RegionPlacer,
                StructurePlaceSettings, StructureTemplate, get_template,
                processor::{
                    HeightmapType, IgnoredBlock, PosRuleTest, ProcessorRule, RuleTest,
                    StructureProcessor, check_block_has_tag,
                },
            },
        },
    },
};

const STRUCTURE_LOCATION_PORTALS: &[&str] = &[
    "ruined_portal/portal_1",
    "ruined_portal/portal_2",
    "ruined_portal/portal_3",
    "ruined_portal/portal_4",
    "ruined_portal/portal_5",
    "ruined_portal/portal_6",
    "ruined_portal/portal_7",
    "ruined_portal/portal_8",
    "ruined_portal/portal_9",
    "ruined_portal/portal_10",
];

const STRUCTURE_LOCATION_GIANT_PORTALS: &[&str] = &[
    "ruined_portal/giant_portal_1",
    "ruined_portal/giant_portal_2",
    "ruined_portal/giant_portal_3",
];

const PROBABILITY_OF_GIANT_PORTAL: f32 = 0.05;

const MIN_Y_INDEX: i32 = 15;

const NETHERRACK_PROBABILITY_BY_DISTANCE: &[f32] = &[
    1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.9, 0.9, 0.8, 0.7, 0.6, 0.4, 0.2,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalPlacement {
    OnLandSurface,
    PartlyBuried,
    OnOceanFloor,
    InMountain,
    Underground,
    InNether,
}

impl VerticalPlacement {
    /// The serialised name of vanilla `VerticalPlacement.CODEC`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "on_land_surface" => Some(Self::OnLandSurface),
            "partly_buried" => Some(Self::PartlyBuried),
            "on_ocean_floor" => Some(Self::OnOceanFloor),
            "in_mountain" => Some(Self::InMountain),
            "underground" => Some(Self::Underground),
            "in_nether" => Some(Self::InNether),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get_heightmap_type(self) -> HeightMap {
        match self {
            Self::OnOceanFloor => HeightMap::OceanFloorWg,
            _ => HeightMap::WorldSurfaceWg,
        }
    }

    const fn get_processor_heightmap_type(self) -> HeightmapType {
        match self {
            Self::OnOceanFloor => HeightmapType::OceanFloorWg,
            _ => HeightmapType::WorldSurfaceWg,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RuinedPortalProperties {
    pub cold: bool,
    pub mossiness: f32,
    pub air_pocket: bool,
    pub overgrown: bool,
    pub vines: bool,
    pub replace_with_blackstone: bool,
}

/// Vanilla `sample`: a probability of 0 or 1 does not draw.
fn sample(random: &mut RandomGenerator, probability: f32) -> bool {
    if probability == 0.0 {
        false
    } else if probability == 1.0 {
        true
    } else {
        random.next_f32() < probability
    }
}

fn get_random_within_interval(random: &mut RandomGenerator, min: i32, max: i32) -> i32 {
    if min < max {
        random.next_inbetween_i32(min, max)
    } else {
        max
    }
}

/// Vanilla `findSuitableY`: the placement's Y, then the first Y below it where at least three of
/// the four box-corner columns hold an opaque block.
#[expect(clippy::too_many_arguments)]
fn find_suitable_y(
    random: &mut RandomGenerator,
    sampler: &mut dyn HeightSampler,
    placement: VerticalPlacement,
    air_pocket: bool,
    surface: i32,
    y_span: i32,
    bounding_box: &BlockBox,
    min_build_height: i32,
) -> i32 {
    let base = min_build_height + MIN_Y_INDEX;
    let y = match placement {
        VerticalPlacement::InNether => {
            if air_pocket {
                random.next_inbetween_i32(32, 100)
            } else if random.next_f32() < 0.5 {
                random.next_inbetween_i32(27, 29)
            } else {
                random.next_inbetween_i32(29, 100)
            }
        }
        VerticalPlacement::InMountain => get_random_within_interval(random, 70, surface - y_span),
        VerticalPlacement::Underground => {
            get_random_within_interval(random, base, surface - y_span)
        }
        VerticalPlacement::PartlyBuried => surface - y_span + random.next_inbetween_i32(2, 8),
        _ => surface,
    };

    let corners = [
        (bounding_box.min.x, bounding_box.min.z),
        (bounding_box.max.x, bounding_box.min.z),
        (bounding_box.min.x, bounding_box.max.z),
        (bounding_box.max.x, bounding_box.max.z),
    ];
    let is_opaque = |state: &'static BlockState| {
        if placement == VerticalPlacement::OnOceanFloor {
            blocks_movement(state, BlockId::from_state_id(state.id))
        } else {
            !state.is_air()
        }
    };
    let mut y = y;
    while y > base {
        let mut opaque = 0;
        for (x, z) in corners {
            if sampler.sample_column_block(x, z, y).is_some_and(is_opaque) {
                opaque += 1;
                if opaque == 3 {
                    return y;
                }
            }
        }
        y -= 1;
    }
    y
}

pub struct RuinedPortalGenerator {
    pub variant: StructureKeys,
}

impl StructureGenerator for RuinedPortalGenerator {
    fn get_structure_position(
        &self,
        mut context: StructureGeneratorContext<'_>,
    ) -> Option<StructurePosition> {
        let setups = Structure::get(&self.variant).setups;
        // Vanilla draws the setup by weight, rolls the air pocket, then picks the template, the
        // rotation and the mirror, in that order.
        let setup = if setups.len() > 1 {
            let total_weight = setups.iter().map(|setup| setup.weight).sum::<f32>();
            let mut roll = context.random.next_f32();
            setups.iter().find(|setup| {
                roll -= setup.weight / total_weight;
                roll < 0.0
            })?
        } else {
            setups.first()?
        };
        let mut properties = RuinedPortalProperties {
            cold: false,
            mossiness: setup.mossiness,
            air_pocket: sample(&mut context.random, setup.air_pocket_probability),
            overgrown: setup.overgrown,
            vines: setup.vines,
            replace_with_blackstone: setup.replace_with_blackstone,
        };
        let portals = if context.random.next_f32() < PROBABILITY_OF_GIANT_PORTAL {
            STRUCTURE_LOCATION_GIANT_PORTALS
        } else {
            STRUCTURE_LOCATION_PORTALS
        };
        let template_name = portals[context.random.next_bounded_i32(portals.len() as i32) as usize];
        let template = get_template(template_name)?;
        let rotation = Rotation::from_index(context.random.next_bounded_i32(4) as u8);
        let mirror = if context.random.next_f32() < 0.5 {
            Mirror::None
        } else {
            Mirror::FrontBack
        };
        let pivot = Vector3::new(template.size.x / 2, 0, template.size.z / 2);
        let placement = VerticalPlacement::from_name(setup.placement)?;
        let chunk_pos = Vector3::new(
            start_block_x(context.chunk_x),
            0,
            start_block_z(context.chunk_z),
        );
        let bounding_box = template.get_bounding_box_with_pivot(chunk_pos, rotation, pivot, mirror);
        let center = bounding_box.get_center();

        let sampler = context.height_sampler.as_deref_mut()?;
        // `getBaseHeight - 1`; `estimate_ocean_floor_height` already returns the occupied height.
        let surface = if placement == VerticalPlacement::OnOceanFloor {
            sampler.estimate_ocean_floor_height(center.x, center.z)
        } else {
            sampler.estimate_height(center.x, center.z) - 1
        };
        let y = find_suitable_y(
            &mut context.random,
            sampler,
            placement,
            properties.air_pocket,
            surface,
            bounding_box.get_block_count_y(),
            &bounding_box,
            context.min_y,
        );
        let template_position = Vector3::new(chunk_pos.x, y, chunk_pos.z);
        // Vanilla `isCold` samples the biome at the piece position; only some setups can roll it.
        if setup.can_be_cold
            && let Some(biome) = sampler.sample_biome(template_position.x, y, template_position.z)
        {
            properties.cold = !biome.weather.warm_enough_to_rain(
                template_position.x,
                y,
                template_position.z,
                context.sea_level,
            );
        }

        let piece = RuinedPortalPiece::new(
            template,
            template_name.to_string(),
            template_position,
            placement,
            properties,
            rotation,
            mirror,
            pivot,
        );

        let mut collector = StructurePiecesCollector::default();
        collector.add_piece(Box::new(piece));

        Some(StructurePosition {
            start_pos: BlockPos::new(template_position.x, y, template_position.z),
            collector: Arc::new(collector.into()),
        })
    }
}

pub struct RuinedPortalPiece {
    pub piece: StructurePiece,
    pub template: Arc<StructureTemplate>,
    pub template_name: String,
    pub place_settings: StructurePlaceSettings,
    pub template_position: Vector3<i32>,
    pub vertical_placement: VerticalPlacement,
    pub properties: RuinedPortalProperties,
}

impl RuinedPortalPiece {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        template: Arc<StructureTemplate>,
        template_name: String,
        template_position: Vector3<i32>,
        vertical_placement: VerticalPlacement,
        properties: RuinedPortalProperties,
        rotation: Rotation,
        mirror: Mirror,
        pivot: Vector3<i32>,
    ) -> Self {
        let place_settings =
            make_settings(mirror, rotation, vertical_placement, pivot, &properties);
        let bounding_box = template.get_bounding_box(&place_settings, template_position);

        Self {
            piece: StructurePiece::new(StructurePieceType::RuinedPortal, bounding_box, 0),
            template,
            template_name,
            place_settings,
            template_position,
            vertical_placement,
            properties,
        }
    }

    fn spread_netherrack(&self, random: &mut RandomGenerator, region: &mut impl BlockPlacer) {
        let follow_ground_surface = self.vertical_placement == VerticalPlacement::OnLandSurface
            || self.vertical_placement == VerticalPlacement::OnOceanFloor;
        let bb = self.piece.bounding_box;
        let center = bb.get_center();
        let center_x = center.x;
        let center_z = center.z;

        let max_distance = NETHERRACK_PROBABILITY_BY_DISTANCE.len() as i32;
        let x_span = bb.max.x - bb.min.x + 1;
        let z_span = bb.max.z - bb.min.z + 1;
        let average_width = i32::midpoint(x_span, z_span);
        let max_adj = (8 - average_width / 2).max(1);
        let distance_adjustment = random.next_bounded_i32(max_adj);

        for x in (center_x - max_distance)..=(center_x + max_distance) {
            for z in (center_z - max_distance)..=(center_z + max_distance) {
                let distance = (x - center_x).abs() + (z - center_z).abs();
                let adjusted_distance = (distance + distance_adjustment).max(0);
                if adjusted_distance < max_distance {
                    let prob = NETHERRACK_PROBABILITY_BY_DISTANCE[adjusted_distance as usize];
                    if random.next_f64() < prob as f64 {
                        // `getSurfaceY` is `getHeight - 1`: the top block.
                        let surface_y = region
                            .heightmap_height(
                                self.vertical_placement.get_processor_heightmap_type(),
                                x,
                                z,
                            )
                            .unwrap_or(1)
                            - 1;
                        let y = if follow_ground_surface {
                            surface_y
                        } else {
                            bb.min.y.min(surface_y)
                        };
                        let pos = Vector3::new(x, y, z);
                        if (y - bb.min.y).abs() <= 3
                            && self.can_block_be_replaced_by_netherrack_or_magma(region, pos)
                        {
                            self.place_netherrack_or_magma(random, region, pos);
                            if self.properties.overgrown {
                                Self::maybe_add_leaves_above(random, region, pos);
                            }
                            self.add_netherrack_drip_column(
                                random,
                                region,
                                pos + Vector3::new(0, -1, 0),
                            );
                        }
                    }
                }
            }
        }
    }

    fn can_block_be_replaced_by_netherrack_or_magma(
        &self,
        region: &impl BlockPlacer,
        pos: Vector3<i32>,
    ) -> bool {
        let state = region.get_block_state(&pos);
        let block_id = state.to_block_id();
        block_id != Block::AIR.id
            && block_id != Block::OBSIDIAN.id
            && !check_block_has_tag(block_id, "#minecraft:features_cannot_replace")
            && (self.vertical_placement == VerticalPlacement::InNether
                || block_id != Block::LAVA.id)
    }

    fn place_netherrack_or_magma(
        &self,
        random: &mut RandomGenerator,
        region: &mut impl BlockPlacer,
        pos: Vector3<i32>,
    ) {
        let state = if !self.properties.cold && random.next_f32() < 0.07 {
            Block::MAGMA_BLOCK.default_state
        } else {
            Block::NETHERRACK.default_state
        };
        region.set_block_state(&pos, state);
    }

    fn add_netherrack_drip_columns_below_portal(
        &self,
        random: &mut RandomGenerator,
        region: &mut impl BlockPlacer,
    ) {
        let bb = self.piece.bounding_box;
        for x in (bb.min.x + 1)..bb.max.x {
            for z in (bb.min.z + 1)..bb.max.z {
                let pos = Vector3::new(x, bb.min.y, z);
                if region.get_block_state(&pos).to_block_id() == Block::NETHERRACK.id {
                    self.add_netherrack_drip_column(
                        random,
                        region,
                        Vector3::new(x, bb.min.y - 1, z),
                    );
                }
            }
        }
    }

    fn add_netherrack_drip_column(
        &self,
        random: &mut RandomGenerator,
        region: &mut impl BlockPlacer,
        start_pos: Vector3<i32>,
    ) {
        self.place_netherrack_or_magma(random, region, start_pos);
        let mut cur = start_pos;
        let mut remaining = 8;
        while remaining > 0 && random.next_f32() < 0.5 {
            cur.y -= 1;
            remaining -= 1;
            self.place_netherrack_or_magma(random, region, cur);
        }
    }

    fn maybe_add_vines(
        random: &mut RandomGenerator,
        region: &mut impl BlockPlacer,
        pos: Vector3<i32>,
    ) {
        use pumpkin_data::Property;
        let state_id = region.get_block_state(&pos);
        let state = state_id.to_state();
        if !state.is_air() && state_id.to_block_id() != Block::VINE.id {
            let dir_idx = random.next_bounded_i32(4);
            // `Plane.HORIZONTAL`: north, east, south, west; the vine grows on the opposite face.
            let (dir, dir_offset, vine_face) = match dir_idx {
                0 => (BlockDirection::North, Vector3::new(0, 0, -1), Property::South(true)),
                1 => (BlockDirection::East, Vector3::new(1, 0, 0), Property::West(true)),
                2 => (BlockDirection::South, Vector3::new(0, 0, 1), Property::North(true)),
                _ => (BlockDirection::West, Vector3::new(-1, 0, 0), Property::East(true)),
            };
            let neighbor_pos = pos + dir_offset;
            // Vanilla `Block.isFaceFull` of the support block's collision shape on `dir`.
            if region.get_block_state(&neighbor_pos).to_state().is_air() && state.is_side_solid(dir)
            {
                let entry =
                    PaletteEntry::with_properties("minecraft:vine".to_string(), vec![vine_face]);
                if let Some(vine_state) =
                    BlockStateResolver::resolve(&entry, Rotation::None, Mirror::None)
                {
                    region.set_block_state(&neighbor_pos, vine_state);
                }
            }
        }
    }

    fn maybe_add_leaves_above(
        random: &mut RandomGenerator,
        region: &mut impl BlockPlacer,
        pos: Vector3<i32>,
    ) {
        if random.next_f32() < 0.5
            && region.get_block_state(&pos).to_block_id() == Block::NETHERRACK.id
        {
            let above = pos + Vector3::new(0, 1, 0);
            if region.get_block_state(&above).to_state().is_air() {
                let entry = PaletteEntry::with_properties(
                    "minecraft:jungle_leaves".to_string(),
                    vec![pumpkin_data::Property::Persistent(true)],
                );
                if let Some(leaves_state) =
                    BlockStateResolver::resolve(&entry, Rotation::None, Mirror::None)
                {
                    region.set_block_state(&above, leaves_state);
                }
            }
        }
    }
}

impl StructurePieceBase for RuinedPortalPiece {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn get_structure_piece(&self) -> &StructurePiece {
        &self.piece
    }
    fn get_structure_piece_mut(&mut self) -> &mut StructurePiece {
        &mut self.piece
    }
    fn place(
        &mut self,
        _chunk: &mut ProtoChunk,
        _block_registry: &dyn WorldPortalExt,
        _random: &mut RandomGenerator,
        _seed: i64,
        _chunk_box: &BlockBox,
    ) {
        // The piece places through `place_in_region`.
    }
    fn place_in_region(
        &mut self,
        cache: &mut dyn crate::generation::proto_chunk::GenerationCache,
        _block_registry: &dyn WorldPortalExt,
        random: &mut RandomGenerator,
        seed: i64,
        chunk_box: &BlockBox,
        _pivot: Option<Vector3<i32>>,
    ) {
        // Vanilla `postProcess`: the chunk holding the template box's centre writes the whole
        // template and the netherrack through the region; the other chunks do nothing.
        let bounding_box = self
            .template
            .get_bounding_box(&self.place_settings, self.template_position);
        if !chunk_box.contains_pos(&bounding_box.get_center()) {
            return;
        }
        let mut region = RegionPlacer(cache);
        let mut enlarged_box = *chunk_box;
        enlarged_box.encompass(&bounding_box);
        crate::generation::structure::template::place_template_with_options(
            &mut region,
            &self.template,
            self.template_position,
            (0, 0),
            self.place_settings.get_rotation(),
            self.place_settings.get_mirror(),
            self.place_settings.get_rotation_pivot(),
            false,
            true,
            self.place_settings.get_processors(),
            Some(&enlarged_box),
            false,
            None,
            Some(seed),
            Some(random),
        );
        self.spread_netherrack(random, &mut region);
        self.add_netherrack_drip_columns_below_portal(random, &mut region);

        if self.properties.vines || self.properties.overgrown {
            // Vanilla `BlockPos.betweenClosedStream(this.getBoundingBox())` iterates X inner,
            // Y middle, Z outer.
            let bb = self.piece.bounding_box;
            for block_pos in BlockPos::between_closed_coords(
                bb.min.x, bb.min.y, bb.min.z, bb.max.x, bb.max.y, bb.max.z,
            ) {
                if self.properties.vines {
                    Self::maybe_add_vines(random, &mut region, block_pos.0);
                }
                if self.properties.overgrown {
                    Self::maybe_add_leaves_above(random, &mut region, block_pos.0);
                }
            }
        }
    }
}

fn make_settings(
    mirror: Mirror,
    rotation: Rotation,
    vertical_placement: VerticalPlacement,
    pivot: Vector3<i32>,
    properties: &RuinedPortalProperties,
) -> StructurePlaceSettings {
    let ignore_processor = if properties.air_pocket {
        StructureProcessor::BlockIgnore(vec![IgnoredBlock {
            block_id: Block::STRUCTURE_BLOCK.id,
            properties: None,
        }])
    } else {
        StructureProcessor::BlockIgnore(vec![
            IgnoredBlock {
                block_id: Block::STRUCTURE_BLOCK.id,
                properties: None,
            },
            IgnoredBlock {
                block_id: Block::AIR.id,
                properties: None,
            },
        ])
    };

    let mut rules = Vec::new();
    rules.push(ProcessorRule {
        position_predicate: PosRuleTest::AlwaysTrue,
        input_predicate: RuleTest::RandomBlockMatch {
            block: Block::GOLD_BLOCK.id,
            probability: 0.3,
        },
        location_predicate: RuleTest::AlwaysTrue,
        output_state: Block::AIR.default_state,
        block_entity_modifier: None,
    });

    let lava_rule = match vertical_placement {
        VerticalPlacement::OnOceanFloor => ProcessorRule {
            position_predicate: PosRuleTest::AlwaysTrue,
            input_predicate: RuleTest::BlockMatch(Block::LAVA.id),
            location_predicate: RuleTest::AlwaysTrue,
            output_state: Block::MAGMA_BLOCK.default_state,
            block_entity_modifier: None,
        },
        _ => {
            if properties.cold {
                ProcessorRule {
                    position_predicate: PosRuleTest::AlwaysTrue,
                    input_predicate: RuleTest::BlockMatch(Block::LAVA.id),
                    location_predicate: RuleTest::AlwaysTrue,
                    output_state: Block::NETHERRACK.default_state,
                    block_entity_modifier: None,
                }
            } else {
                ProcessorRule {
                    position_predicate: PosRuleTest::AlwaysTrue,
                    input_predicate: RuleTest::RandomBlockMatch {
                        block: Block::LAVA.id,
                        probability: 0.2,
                    },
                    location_predicate: RuleTest::AlwaysTrue,
                    output_state: Block::MAGMA_BLOCK.default_state,
                    block_entity_modifier: None,
                }
            }
        }
    };
    rules.push(lava_rule);

    if !properties.cold {
        rules.push(ProcessorRule {
            position_predicate: PosRuleTest::AlwaysTrue,
            input_predicate: RuleTest::RandomBlockMatch {
                block: Block::NETHERRACK.id,
                probability: 0.07,
            },
            location_predicate: RuleTest::AlwaysTrue,
            output_state: Block::MAGMA_BLOCK.default_state,
            block_entity_modifier: None,
        });
    }

    let mut settings = StructurePlaceSettings::new()
        .set_rotation(rotation)
        .set_mirror(mirror)
        .set_rotation_pivot(pivot)
        .add_processor(ignore_processor)
        .add_processor(StructureProcessor::Rule(rules))
        .add_processor(StructureProcessor::BlockAge {
            mossiness: properties.mossiness,
        })
        .add_processor(StructureProcessor::ProtectedBlocks(
            crate::generation::structure::template::processor::BlockTagFilter::Static(
                pumpkin_data::tag::Block::MINECRAFT_FEATURES_CANNOT_REPLACE.1,
            ),
        ))
        .add_processor(StructureProcessor::LavaSubmergedBlock);

    if properties.replace_with_blackstone {
        settings = settings.add_processor(StructureProcessor::BlackstoneReplace);
    }

    settings
}
