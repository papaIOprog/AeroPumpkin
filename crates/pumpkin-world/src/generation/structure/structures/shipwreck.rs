use std::sync::Arc;

use pumpkin_data::{Block, Mirror, Rotation};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::{
    math::{block_box::BlockBox, position::BlockPos, vector3::Vector3},
    random::{RandomGenerator, RandomImpl},
};

use crate::{
    ProtoChunk,
    generation::{
        positions::chunk_pos::{get_center_x, get_center_z, start_block_x, start_block_z},
        structure::{
            piece::StructurePieceType,
            structures::{
                StructureGenerator, StructureGeneratorContext, StructurePiece, StructurePieceBase,
                StructurePiecesCollector, StructurePosition, WorldPortalExt,
            },
            template::{
                BlockPlacer, RegionPlacer, StructureTemplate, get_template,
                place_template_with_options,
                processor::{HeightmapType, IgnoredBlock, StructureProcessor},
            },
        },
    },
};

const NUMBER_OF_BLOCKS_ALLOWED_IN_WORLD_GEN_REGION: i32 = 32;
pub const PIVOT: Vector3<i32> = Vector3::new(4, 0, 15);

const STRUCTURE_LOCATION_BEACHED: &[&str] = &[
    "shipwreck/with_mast",
    "shipwreck/sideways_full",
    "shipwreck/sideways_fronthalf",
    "shipwreck/sideways_backhalf",
    "shipwreck/rightsideup_full",
    "shipwreck/rightsideup_fronthalf",
    "shipwreck/rightsideup_backhalf",
    "shipwreck/with_mast_degraded",
    "shipwreck/rightsideup_full_degraded",
    "shipwreck/rightsideup_fronthalf_degraded",
    "shipwreck/rightsideup_backhalf_degraded",
];

const STRUCTURE_LOCATION_OCEAN: &[&str] = &[
    "shipwreck/with_mast",
    "shipwreck/upsidedown_full",
    "shipwreck/upsidedown_fronthalf",
    "shipwreck/upsidedown_backhalf",
    "shipwreck/sideways_full",
    "shipwreck/sideways_fronthalf",
    "shipwreck/sideways_backhalf",
    "shipwreck/rightsideup_full",
    "shipwreck/rightsideup_fronthalf",
    "shipwreck/rightsideup_backhalf",
    "shipwreck/with_mast_degraded",
    "shipwreck/upsidedown_full_degraded",
    "shipwreck/upsidedown_fronthalf_degraded",
    "shipwreck/upsidedown_backhalf_degraded",
    "shipwreck/sideways_full_degraded",
    "shipwreck/sideways_fronthalf_degraded",
    "shipwreck/sideways_backhalf_degraded",
    "shipwreck/rightsideup_full_degraded",
    "shipwreck/rightsideup_fronthalf_degraded",
    "shipwreck/rightsideup_backhalf_degraded",
];

const MARKERS_TO_LOOT: &[(&str, &str)] = &[
    ("map_chest", "minecraft:chests/shipwreck_map"),
    ("treasure_chest", "minecraft:chests/shipwreck_treasure"),
    ("supply_chest", "minecraft:chests/shipwreck_supply"),
];

pub struct ShipwreckGenerator {
    pub is_beached: bool,
}

impl StructureGenerator for ShipwreckGenerator {
    fn get_structure_position(
        &self,
        mut context: StructureGeneratorContext<'_>,
    ) -> Option<StructurePosition> {
        let center_x = get_center_x(context.chunk_x);
        let center_z = get_center_z(context.chunk_z);

        let center_y = if self.is_beached {
            context
                .height_sampler
                .as_deref_mut()
                .map_or(64, |s| s.estimate_height(center_x, center_z))
        } else {
            context
                .height_sampler
                .as_deref_mut()
                .map_or(context.sea_level, |s| {
                    s.estimate_ocean_floor_height(center_x, center_z)
                })
        };

        let rotation_idx = context.random.next_bounded_i32(4) as u8;
        let rotation = Rotation::from_index(rotation_idx);

        let start_x = start_block_x(context.chunk_x);
        let start_z = start_block_z(context.chunk_z);
        let position = Vector3::new(start_x, 90, start_z);

        let pool = if self.is_beached {
            STRUCTURE_LOCATION_BEACHED
        } else {
            STRUCTURE_LOCATION_OCEAN
        };
        let template_idx = context.random.next_bounded_i32(pool.len() as i32) as usize;
        let template_name = pool[template_idx];
        let template = get_template(template_name)?;

        let mut piece = ShipwreckPiece::new(template, position, rotation, self.is_beached);

        if piece.is_too_big_to_fit_in_world_gen_region() {
            let bb = piece.piece.bounding_box;
            let height = if self.is_beached {
                // `getLowestY`: the lowest occupied height (first free minus one) of the box corners.
                let min_y = context.height_sampler.as_deref_mut().map_or(64, |sampler| {
                    let c0 = sampler.estimate_height(bb.min.x, bb.min.z) - 1;
                    let c1 = sampler.estimate_height(bb.min.x, bb.max.z) - 1;
                    let c2 = sampler.estimate_height(bb.max.x, bb.min.z) - 1;
                    let c3 = sampler.estimate_height(bb.max.x, bb.max.z) - 1;
                    c0.min(c1).min(c2).min(c3)
                });
                piece.calculate_beached_position(min_y, &mut context.random)
            } else if let Some(sampler) = context.height_sampler.as_deref_mut() {
                // `getMeanFirstOccupiedHeight` of the box corners.
                let c0 = sampler.estimate_height(bb.min.x, bb.min.z) - 1;
                let c1 = sampler.estimate_height(bb.min.x, bb.max.z) - 1;
                let c2 = sampler.estimate_height(bb.max.x, bb.min.z) - 1;
                let c3 = sampler.estimate_height(bb.max.x, bb.max.z) - 1;
                (c0 + c1 + c2 + c3) / 4
            } else {
                context.sea_level
            };

            piece.adjust_position_height(height);
        }

        let mut collector = StructurePiecesCollector::default();
        collector.add_piece(Box::new(piece));

        Some(StructurePosition {
            start_pos: BlockPos::new(center_x, center_y, center_z),
            collector: Arc::new(collector.into()),
        })
    }
}

pub struct ShipwreckPiece {
    piece: StructurePiece,
    template: Arc<StructureTemplate>,
    rotation: Rotation,
    template_position: Vector3<i32>,
    is_beached: bool,
    height_adjusted: bool,
}

impl ShipwreckPiece {
    #[must_use]
    pub fn new(
        template: Arc<StructureTemplate>,
        position: Vector3<i32>,
        rotation: Rotation,
        is_beached: bool,
    ) -> Self {
        let bounding_box = StructureTemplate::get_bounding_box_static(
            position,
            rotation,
            PIVOT,
            Mirror::None,
            template.size,
        );

        Self {
            piece: StructurePiece::new(StructurePieceType::Shipwreck, bounding_box, 0),
            template,
            rotation,
            template_position: position,
            is_beached,
            height_adjusted: false,
        }
    }

    #[must_use]
    pub fn is_too_big_to_fit_in_world_gen_region(&self) -> bool {
        self.template.size.x > NUMBER_OF_BLOCKS_ALLOWED_IN_WORLD_GEN_REGION
            || self.template.size.y > NUMBER_OF_BLOCKS_ALLOWED_IN_WORLD_GEN_REGION
    }

    #[must_use]
    pub fn calculate_beached_position(&self, min_y: i32, random: &mut RandomGenerator) -> i32 {
        min_y - self.template.size.y / 2 - random.next_bounded_i32(3)
    }

    pub fn adjust_position_height(&mut self, new_height: i32) {
        self.height_adjusted = true;
        self.template_position.y = new_height;
        self.piece.bounding_box = StructureTemplate::get_bounding_box_static(
            self.template_position,
            self.rotation,
            PIVOT,
            Mirror::None,
            self.template.size,
        );
    }

    fn handle_data_marker(
        marker_id: &str,
        position: Vector3<i32>,
        region: &mut impl BlockPlacer,
        random: &mut RandomGenerator,
        chunk_box: &BlockBox,
    ) {
        let Some((_, loot_table)) = MARKERS_TO_LOOT.iter().find(|(k, _)| *k == marker_id) else {
            return;
        };

        let chest_pos = Vector3::new(position.x, position.y - 1, position.z);
        if !chunk_box.contains_pos(&chest_pos) {
            return;
        }

        // Vanilla `RandomizableContainer.setBlockEntityLootTable(level, random, pos.below(), loot)`.
        let mut chest_nbt = NbtCompound::new();
        chest_nbt.put_string("id", "minecraft:chest".to_string());
        chest_nbt.put_int("x", chest_pos.x);
        chest_nbt.put_int("y", chest_pos.y);
        chest_nbt.put_int("z", chest_pos.z);
        chest_nbt.put_string("LootTable", (*loot_table).to_string());
        chest_nbt.put_long("LootTableSeed", random.next_i64());
        region.add_block_entity(chest_nbt);
    }

    fn place_in_placer(
        &mut self,
        region: &mut impl BlockPlacer,
        random: &mut RandomGenerator,
        seed: i64,
        chunk_box: &BlockBox,
    ) {
        if !self.height_adjusted && !self.is_too_big_to_fit_in_world_gen_region() {
            let heightmap_type = if self.is_beached {
                HeightmapType::WorldSurfaceWg
            } else {
                HeightmapType::OceanFloorWg
            };

            let template_size = self.template.size;
            let area = template_size.x * template_size.z;
            let (mean, min_y) = if area == 0 {
                let h = region
                    .heightmap_height(
                        heightmap_type,
                        self.template_position.x,
                        self.template_position.z,
                    )
                    .unwrap_or(64);
                (h, h)
            } else {
                // Vanilla `ShipwreckPiece.postProcess`: averages `level.getHeight` (first free y)
                // across the full footprint through the 3x3 region.
                let mut min_y = i32::MAX;
                let mut total = 0;
                let mut count = 0;
                for pos in BlockPos::between_closed_coords(
                    self.template_position.x,
                    self.template_position.y,
                    self.template_position.z,
                    self.template_position.x + template_size.x - 1,
                    self.template_position.y,
                    self.template_position.z + template_size.z - 1,
                ) {
                    if let Some(h) = region.heightmap_height(heightmap_type, pos.0.x, pos.0.z) {
                        total += h;
                        min_y = min_y.min(h);
                        count += 1;
                    }
                }
                if count == 0 {
                    (64, 64)
                } else {
                    (total / count, min_y)
                }
            };

            let target_y = if self.is_beached {
                self.calculate_beached_position(min_y, random)
            } else {
                mean
            };

            self.adjust_position_height(target_y);
        }

        let processors = [StructureProcessor::BlockIgnore(vec![
            IgnoredBlock {
                block_id: Block::STRUCTURE_BLOCK.id,
                properties: None,
            },
            IgnoredBlock {
                block_id: Block::AIR.id,
                properties: None,
            },
        ])];
        place_template_with_options(
            region,
            &self.template,
            self.template_position,
            (0, 0),
            self.rotation,
            Mirror::None,
            PIVOT,
            false,
            true,
            &processors,
            Some(chunk_box),
            false,
            None,
            Some(seed),
            Some(random),
        );

        // Process data markers (`TemplateStructurePiece.postProcess`).
        for block in &self.template.blocks {
            let palette_entry = &self.template.palette[block.state as usize];
            if palette_entry.name == "minecraft:structure_block"
                && let Some(nbt) = &block.nbt
            {
                let mode = nbt.get_string("mode").unwrap_or("");
                if mode == "DATA" {
                    let metadata = nbt.get_string("metadata").unwrap_or("");
                    let rel_pos = StructureTemplate::transform_block_pos(
                        block.pos,
                        Mirror::None,
                        self.rotation,
                        PIVOT,
                    );
                    let world_pos = self.template_position + rel_pos;
                    if chunk_box.contains_pos(&world_pos) {
                        Self::handle_data_marker(metadata, world_pos, region, random, chunk_box);
                    }
                }
            }
        }
    }
}

impl StructurePieceBase for ShipwreckPiece {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn get_structure_piece(&self) -> &StructurePiece {
        &self.piece
    }

    fn get_structure_piece_mut(&mut self) -> &mut StructurePiece {
        &mut self.piece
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
        let mut region = RegionPlacer(cache);
        self.place_in_placer(&mut region, random, seed, chunk_box);
    }

    fn place(
        &mut self,
        chunk: &mut ProtoChunk,
        _block_registry: &dyn WorldPortalExt,
        random: &mut RandomGenerator,
        seed: i64,
        chunk_box: &BlockBox,
    ) {
        self.place_in_placer(chunk, random, seed, chunk_box);
    }
}
