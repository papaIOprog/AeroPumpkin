//! NBT Structure Template System
//!
//! This module provides functionality for loading and placing Minecraft structure
//! templates from `.nbt` files. This enables exact vanilla structure matching and
//! dramatically simplifies implementing structures like igloos, shipwrecks, villages, etc.
//!
//! # Architecture
//!
//! - [`StructureTemplate`]: Represents a loaded NBT template with size, palette, and blocks
//! - [`TemplatePiece`]: A structure piece that places blocks from a template
//! - [`Rotation`] and [`Mirror`]: Transform positions and block properties
//! - [`TemplateCache`]: Lazy-loading cache for embedded template files
//!
//! # Example Usage
//!
//! ```ignore
//! use pumpkin_world::generation::structure::template::{TemplateCache, TemplatePiece};
//! use pumpkin_data::Rotation;
//!
//! // Load a template from the cache
//! let template = TemplateCache::get("igloo/top").expect("Template not found");
//!
//! // Create a piece to place the template
//! let piece = TemplatePiece::new(template, rotation, mirror, position);
//! ```

pub(crate) mod block_state_resolver;
mod cache;
pub mod processor;
mod structure_template;
mod template_piece;

use pumpkin_data::BlockStateId;
use pumpkin_data::Mirror;
use pumpkin_data::Rotation;
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::random::{RandomGenerator, RandomImpl, hash_block_pos, legacy_rand::LegacyRand};

use crate::ProtoChunk;

pub use block_state_resolver::BlockStateResolver;
pub use cache::{
    TemplateCache, all_embedded_datapack_names, all_pool_names, all_structure_names,
    all_template_names, get_template, global_cache,
};
pub use processor::{
    StructureProcessor, clear_dynamic_processors, load_processor_list,
    register_dynamic_processor_list,
};
pub use pumpkin_data::{BlockState, Mirror as BlockMirror, Rotation as BlockRotation};
pub use structure_template::{
    JigsawBlockInfo, Palette, PaletteEntry, SimplePalette, StructureBlockInfo, StructureEntityInfo,
    StructurePlaceSettings, StructureTemplate, TemplateBlock, TemplateEntity,
};
pub use template_piece::TemplatePiece;

/// Abstraction over block placement, implemented by both [`ProtoChunk`] (worldgen) and
/// [`WorldBlockPlacer`] (live `/place template` command).
pub trait BlockPlacer {
    fn get_block_state(&self, pos: &Vector3<i32>) -> BlockStateId;
    fn set_block_state(&mut self, pos: &Vector3<i32>, state: &BlockState);
    fn add_block_entity(&mut self, nbt: NbtCompound);
    /// The first free y of `heightmap` at `x`/`z` (vanilla `LevelReader.getHeight`), or `None`
    /// where no heightmap is tracked, which leaves `GravityProcessor` inactive.
    fn heightmap_height(
        &self,
        _heightmap: processor::HeightmapType,
        _x: i32,
        _z: i32,
    ) -> Option<i32> {
        None
    }
}

/// `BlockPlacer` over the 3×3 generation region, the way vanilla's `WorldGenRegion` lets a
/// structure piece write into the neighbouring chunks.
pub struct RegionPlacer<'a>(pub &'a mut dyn crate::generation::proto_chunk::GenerationCache);

impl BlockPlacer for RegionPlacer<'_> {
    fn get_block_state(&self, pos: &Vector3<i32>) -> BlockStateId {
        crate::generation::proto_chunk::GenerationCache::get_block_state(self.0, pos)
    }

    fn set_block_state(&mut self, pos: &Vector3<i32>, state: &BlockState) {
        crate::generation::proto_chunk::GenerationCache::set_block_state(self.0, pos, state);
    }

    fn add_block_entity(&mut self, nbt: NbtCompound) {
        let pos = Vector3::new(
            nbt.get_int("x").unwrap_or(0),
            nbt.get_int("y").unwrap_or(0),
            nbt.get_int("z").unwrap_or(0),
        );
        self.0.add_block_entity(&pos, nbt);
    }

    fn heightmap_height(&self, heightmap: processor::HeightmapType, x: i32, z: i32) -> Option<i32> {
        let map = match heightmap {
            processor::HeightmapType::WorldSurfaceWg => pumpkin_util::HeightMap::WorldSurfaceWg,
            processor::HeightmapType::WorldSurface => pumpkin_util::HeightMap::WorldSurface,
            processor::HeightmapType::OceanFloorWg => pumpkin_util::HeightMap::OceanFloorWg,
            processor::HeightmapType::OceanFloor => pumpkin_util::HeightMap::OceanFloor,
            processor::HeightmapType::MotionBlocking => pumpkin_util::HeightMap::MotionBlocking,
            processor::HeightmapType::MotionBlockingNoLeaves => {
                pumpkin_util::HeightMap::MotionBlockingNoLeaves
            }
        };
        if !self.0.has_chunk(x >> 4, z >> 4) {
            return None;
        }
        Some(self.0.get_top_y(&map, x, z))
    }
}

/// Vanilla block entities that are `RandomizableContainer`: the template's random draws their
/// `LootTableSeed` as they are placed.
const RANDOMIZABLE_CONTAINERS: &[&str] = &[
    "chest",
    "trapped_chest",
    "barrel",
    "dispenser",
    "dropper",
    "crafter",
    "white_shulker_box",
    "orange_shulker_box",
    "magenta_shulker_box",
    "light_blue_shulker_box",
    "yellow_shulker_box",
    "lime_shulker_box",
    "pink_shulker_box",
    "gray_shulker_box",
    "light_gray_shulker_box",
    "cyan_shulker_box",
    "purple_shulker_box",
    "blue_shulker_box",
    "brown_shulker_box",
    "green_shulker_box",
    "red_shulker_box",
    "black_shulker_box",
];

/// Places a template at a world origin with an un-rotated XZ offset.
///
/// All rotation is handled internally:
/// - The offset is rotated to position the template correctly
/// - Block positions within the template are rotated
/// - Directional block properties (facing, axis, etc.) are rotated
/// - Block entities are created from template NBT data
///
/// `origin` is the base world position (x, y, z).
/// `offset` is the un-rotated XZ offset from origin (`x_offset`, `z_offset`) - rotation is applied automatically.
#[allow(clippy::too_many_arguments)]
pub fn place_template(
    placer: &mut impl BlockPlacer,
    template: &StructureTemplate,
    origin: Vector3<i32>,
    offset: (i32, i32),
    rotation: Rotation,
    skip_air: bool,
    apply_waterlogging: bool,
    processors: &[StructureProcessor],
    chunk_box: Option<&pumpkin_util::math::block_box::BlockBox>,
) {
    place_template_with_options(
        placer,
        template,
        origin,
        offset,
        rotation,
        Mirror::None,
        Vector3::new(0, 0, 0),
        skip_air,
        apply_waterlogging,
        processors,
        chunk_box,
        false,
        None,
        None,
        None,
    );
}

/// One block of a template after the processor chain ran (`StructureTemplate.placeInWorld`).
struct PendingBlock {
    world_pos: Vector3<i32>,
    /// Result of the processor chain so far (unmirrored, unrotated, matching vanilla
    /// `StructureTemplate.processBlockInfos`).
    state: &'static BlockState,
    nbt: Option<NbtCompound>,
    /// The palette entry before any processor, which is what vanilla hands processors that
    /// inspect `originalBlockInfo` (`BlockRotProcessor`).
    raw_state: &'static BlockState,
    raw_nbt: Option<NbtCompound>,
}

/// Vanilla `Util.shuffle`: Fisher–Yates from the end, `nextInt(i)` for each `i`.
fn shuffle_from_end(order: &mut [usize], rng: &mut impl RandomImpl) {
    for i in (1..order.len()).rev() {
        order.swap(i, rng.next_bounded_i32(i as i32 + 1) as usize);
    }
}

/// Places a template the way `StructureTemplate.placeInWorld` does.
///
/// The processor chain runs over every block first (`processBlockInfos`), then each
/// `CappedProcessor` applies its delegate to a random subset (`finalizeProcessing`), then the
/// blocks are written. `pivot` is the structure start that position predicates measure distances
/// from (the `postProcess` pivot); `level_seed` seeds `CappedProcessor`'s random. `piece_random`
/// is the placing structure's random, which draws one `LootTableSeed` per randomizable container
/// in placement order. All three are `None` outside world generation.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn place_template_with_options(
    placer: &mut impl BlockPlacer,
    template: &StructureTemplate,
    origin: Vector3<i32>,
    offset: (i32, i32),
    rotation: Rotation,
    mirror: Mirror,
    rotation_pivot: Vector3<i32>,
    skip_air: bool,
    apply_waterlogging: bool,
    processors: &[StructureProcessor],
    chunk_box: Option<&pumpkin_util::math::block_box::BlockBox>,
    keep_jigsaws: bool,
    pivot: Option<Vector3<i32>>,
    level_seed: Option<i64>,
    mut piece_random: Option<&mut RandomGenerator>,
) {
    let (rotated_ox, rotated_oz) = rotation.rotate_offset(offset.0, offset.1);
    let world_x = origin.x + rotated_ox;
    let world_z = origin.z + rotated_oz;
    let pivot = pivot.unwrap_or(origin);

    let has_capped = processors
        .iter()
        .any(|p| matches!(p, StructureProcessor::Capped { .. }));
    let has_gravity = processors
        .iter()
        .any(|p| matches!(p, StructureProcessor::Gravity { .. }));

    // Phase 1: `processBlockInfos`. Vanilla runs processors on the unrotated/unmirrored
    // template state at the transformed world position, then applies mirror/rotate and
    // waterlogging in `placeInWorld`.
    let mut pending: Vec<PendingBlock> = Vec::with_capacity(template.blocks.len());
    for block in &template.blocks {
        let palette_entry = &template.palette[block.state as usize];

        // Structure blocks are data markers.
        if palette_entry.name == "minecraft:structure_block" {
            continue;
        }

        let block_entity_nbt = block.nbt.clone();
        let placed_entry = palette_entry;

        // Structure void preserves the existing block.
        if placed_entry.name == "minecraft:structure_void" {
            continue;
        }

        let local_pos =
            StructureTemplate::transform_block_pos(block.pos, mirror, rotation, rotation_pivot);

        let wx = world_x + local_pos.x;
        let wy = origin.y + local_pos.y;
        let wz = world_z + local_pos.z;

        // Without `CappedProcessor`, out-of-box blocks cannot affect any other block's shuffle.
        // Without `GravityProcessor`, Y is fixed here too.
        if !has_capped
            && let Some(bbox) = chunk_box
            && (wx < bbox.min.x
                || wx > bbox.max.x
                || wz < bbox.min.z
                || wz > bbox.max.z
                || (!has_gravity && (wy < bbox.min.y || wy > bbox.max.y)))
        {
            continue;
        }

        // Resolve unrotated, unmirrored state for the processor chain (`processBlockInfos`).
        let Some(state) = BlockStateResolver::resolve_simple(placed_entry) else {
            continue;
        };

        let mut world_pos = Vector3::new(wx, wy, wz);
        let raw_state = state;
        let raw_nbt = block_entity_nbt.clone();
        let mut current_state = state;
        let mut current_nbt = block_entity_nbt;
        let mut alive = true;
        for processor in processors {
            match processor {
                // `CappedProcessor` passes through here; it acts in phase 2 (`finalizeProcessing`).
                StructureProcessor::Capped { .. } => {}
                // `GravityProcessor` moves `world_pos.y` in place during `processBlockInfos`.
                StructureProcessor::Gravity { heightmap, offset } => {
                    if let Some(height) =
                        placer.heightmap_height(*heightmap, world_pos.x, world_pos.z)
                    {
                        world_pos.y = height + *offset + block.pos.y;
                    }
                }
                _ => {
                    let mut context = processor::ProcessorContext {
                        structure_start: pivot,
                        capped_limits: Vec::new(),
                        capped_counts: Vec::new(),
                    };
                    let mut rng =
                        LegacyRand::from_seed(
                            hash_block_pos(world_pos.x, world_pos.y, world_pos.z) as u64,
                        );
                    if processor
                        .process_block(
                            placer,
                            world_pos,
                            raw_state,
                            &raw_nbt,
                            &mut current_state,
                            &mut current_nbt,
                            &mut context,
                            &mut rng,
                        )
                        .is_none()
                    {
                        alive = false;
                        break;
                    }
                }
            }
        }
        if !alive {
            continue;
        }

        pending.push(PendingBlock {
            world_pos,
            state: current_state,
            nbt: current_nbt,
            raw_state,
            raw_nbt,
        });
    }

    // Phase 2: `finalizeProcessing`, which only `CappedProcessor` overrides. The random is
    // `RandomSource.create(levelSeed).forkPositional().at(pos)`: each capped processor in the
    // list draws from a fresh copy of that stream.
    if let Some(level_seed) = level_seed {
        let factory_seed = LegacyRand::from_seed(level_seed as u64).next_i64();
        let capped_seed = (hash_block_pos(world_x, origin.y, world_z) as i64 ^ factory_seed) as u64;
        for processor in processors {
            if let StructureProcessor::Capped { limit, delegate } = processor {
                let mut random = LegacyRand::from_seed(capped_seed);
                let cap = (limit.get(&mut random) as usize).min(pending.len());
                if cap < 1 {
                    continue;
                }
                let mut order: Vec<usize> = (0..pending.len()).collect();
                shuffle_from_end(&mut order, &mut random);
                let mut count = 0;
                let mut removed = Vec::new();
                for i in order {
                    if count >= cap {
                        break;
                    }
                    let entry = &mut pending[i];
                    let mut context = processor::ProcessorContext {
                        structure_start: pivot,
                        capped_limits: Vec::new(),
                        capped_counts: Vec::new(),
                    };
                    let mut rng = LegacyRand::from_seed(hash_block_pos(
                        entry.world_pos.x,
                        entry.world_pos.y,
                        entry.world_pos.z,
                    ) as u64);
                    let before = (entry.state.id, entry.nbt.clone());
                    let kept = delegate
                        .process_block(
                            placer,
                            entry.world_pos,
                            entry.raw_state,
                            &entry.raw_nbt,
                            &mut entry.state,
                            &mut entry.nbt,
                            &mut context,
                            &mut rng,
                        )
                        .is_some();
                    // Vanilla counts every block the delegate changed or dropped towards the cap.
                    if !kept || entry.state.id != before.0 || entry.nbt != before.1 {
                        count += 1;
                        if !kept {
                            removed.push(i);
                        }
                    }
                }
                for i in removed.into_iter().rev() {
                    pending.remove(i);
                }
            }
        }
    }

    // Phase 3: write the blocks (`StructureTemplate.placeInWorld`).
    for entry in pending {
        let PendingBlock {
            world_pos,
            state,
            nbt,
            ..
        } = entry;
        if let Some(bbox) = chunk_box
            && !bbox.contains_pos(&world_pos)
        {
            continue;
        }
        // Legacy pool elements ignore air after jigsaw replacement and custom processors.
        if skip_air && state.id.to_block_id() == pumpkin_data::Block::AIR.id {
            continue;
        }

        // Vanilla applies mirror then rotation after `processBlockInfos` so blocks generated by
        // processors (such as `BlockAgeProcessor` stairs) transform with the template.
        let mut state = state.mirror(mirror).rotate(rotation);
        let mut nbt = nbt;
        // Vanilla `TemplateStructurePiece.postProcess`: pieces without `JigsawReplacementProcessor`
        // (such as ruined portals) let jigsaw blocks pass `BlockIgnoreProcessor.STRUCTURE_AND_AIR`
        // and replace them with `final_state` after `placeInWorld`, without rotating `final_state`.
        if !keep_jigsaws && state.id.to_block_id() == pumpkin_data::Block::JIGSAW.id {
            let final_state = nbt
                .as_ref()
                .and_then(|tag| tag.get_string("final_state"))
                .unwrap_or("minecraft:air");
            let entry = PaletteEntry::from_string(final_state);
            if entry.name == "minecraft:structure_void" {
                continue;
            }
            state = BlockStateResolver::resolve_simple(&entry)
                .unwrap_or(pumpkin_data::Block::AIR.default_state);
            nbt = None;
        }
        if apply_waterlogging
            && placer.get_block_state(&world_pos).to_block_id() == pumpkin_data::Block::WATER.id
            && let Some(waterlogged) = state.set_waterlogged(true)
        {
            state = waterlogged;
        }

        placer.set_block_state(&world_pos, state);

        // Create block entities for interactive blocks (furnaces, chests, etc.)
        let final_block = pumpkin_data::Block::from_id(state.id.to_block_id());
        let block_entity_id = get_block_entity_id(final_block.name);
        if nbt.is_some() || block_entity_id.is_some() {
            let fallback_id = block_entity_id.unwrap_or(final_block.name);
            let mut placed_nbt = NbtCompound::new();

            placed_nbt.put_string("id", fallback_id.to_string());
            placed_nbt.put_int("x", world_pos.x);
            placed_nbt.put_int("y", world_pos.y);
            placed_nbt.put_int("z", world_pos.z);

            if let Some(template_nbt) = &nbt {
                for (key, value) in &template_nbt.child_tags {
                    if key.as_ref() != "x" && key.as_ref() != "y" && key.as_ref() != "z" {
                        placed_nbt.child_tags.insert(key.clone(), value.clone());
                    }
                }
            }

            // Vanilla `StructureTemplate.placeInWorld`: only blocks with template NBT trigger
            // `RandomizableContainer` `LootTableSeed` draws from the placing random.
            let container = final_block
                .name
                .strip_prefix("minecraft:")
                .unwrap_or(final_block.name);
            if nbt.is_some() && RANDOMIZABLE_CONTAINERS.contains(&container) {
                if let Some(random) = piece_random.as_deref_mut() {
                    placed_nbt.put_long("LootTableSeed", random.next_i64());
                } else if placed_nbt.get_string("LootTable").is_some()
                    && placed_nbt.get_long("LootTableSeed").is_none()
                {
                    let mut random =
                        LegacyRand::from_seed(
                            hash_block_pos(world_pos.x, world_pos.y, world_pos.z) as u64,
                        );
                    placed_nbt.put_long("LootTableSeed", random.next_i64());
                }
            }

            placer.add_block_entity(placed_nbt);
        }
    }
}

pub(crate) fn place_template_entities(
    chunk: &mut ProtoChunk,
    template: &StructureTemplate,
    origin: Vector3<i32>,
    rotation: Rotation,
    chunk_box: &pumpkin_util::math::block_box::BlockBox,
) {
    for entity in &template.entities {
        let block_pos = rotation.transform_pos(entity.block_pos, template.size);
        let world_block_pos = Vector3::new(
            origin.x + block_pos.x,
            origin.y + block_pos.y,
            origin.z + block_pos.z,
        );
        if !chunk_box.contains_pos(&world_block_pos) {
            continue;
        }

        let pos = match rotation {
            Rotation::None => entity.pos,
            Rotation::Clockwise90 => Vector3::new(
                f64::from(template.size.z) - entity.pos.z,
                entity.pos.y,
                entity.pos.x,
            ),
            Rotation::Rotate180 => Vector3::new(
                f64::from(template.size.x) - entity.pos.x,
                entity.pos.y,
                f64::from(template.size.z) - entity.pos.z,
            ),
            Rotation::CounterClockwise90 => Vector3::new(
                entity.pos.z,
                entity.pos.y,
                f64::from(template.size.x) - entity.pos.x,
            ),
        };
        let mut nbt = entity.nbt.clone();
        nbt.put(
            "Pos",
            NbtTag::List(vec![
                (f64::from(origin.x) + pos.x).into(),
                (f64::from(origin.y) + pos.y).into(),
                (f64::from(origin.z) + pos.z).into(),
            ]),
        );
        nbt.child_tags.remove("UUID");

        if let Some(rotation_nbt) = nbt.get_list("Rotation")
            && rotation_nbt.len() == 2
        {
            let yaw = rotation_nbt[0].extract_float().unwrap_or_default()
                + match rotation {
                    Rotation::None => 0.0,
                    Rotation::Clockwise90 => 90.0,
                    Rotation::Rotate180 => 180.0,
                    Rotation::CounterClockwise90 => 270.0,
                };
            let pitch = rotation_nbt[1].extract_float().unwrap_or_default();
            nbt.put("Rotation", NbtTag::List(vec![yaw.into(), pitch.into()]));
        }

        chunk.add_structure_entity(nbt);
    }
}

/// Returns the block entity ID for blocks that require one, or None if not needed.
pub(crate) fn get_block_entity_id(block_name: &str) -> Option<&'static str> {
    let name = block_name.strip_prefix("minecraft:").unwrap_or(block_name);
    match name {
        "furnace" => Some("minecraft:furnace"),
        "chest" => Some("minecraft:chest"),
        "trapped_chest" => Some("minecraft:trapped_chest"),
        "barrel" => Some("minecraft:barrel"),
        "hopper" => Some("minecraft:hopper"),
        "dropper" => Some("minecraft:dropper"),
        "dispenser" => Some("minecraft:dispenser"),
        "brewing_stand" => Some("minecraft:brewing_stand"),
        "blast_furnace" => Some("minecraft:blast_furnace"),
        "smoker" => Some("minecraft:smoker"),
        "shulker_box" => Some("minecraft:shulker_box"),
        "bed" => Some("minecraft:bed"),
        "suspicious_sand" | "suspicious_gravel" => Some("minecraft:brushable_block"),
        "decorated_pot" => Some("minecraft:decorated_pot"),
        "spawner" => Some("minecraft:mob_spawner"),
        "trial_spawner" => Some("minecraft:trial_spawner"),
        "vault" => Some("minecraft:vault"),
        "crafter" => Some("minecraft:crafter"),
        "chiseled_bookshelf" => Some("minecraft:chiseled_bookshelf"),
        "beehive" | "bee_nest" => Some("minecraft:beehive"),
        "campfire" | "soul_campfire" => Some("minecraft:campfire"),
        "sculk_sensor" | "calibrated_sculk_sensor" => Some("minecraft:sculk_sensor"),
        "sculk_catalyst" => Some("minecraft:sculk_catalyst"),
        "sculk_shrieker" => Some("minecraft:sculk_shrieker"),
        "dragon_head"
        | "dragon_wall_head"
        | "skeleton_skull"
        | "skeleton_wall_skull"
        | "wither_skeleton_skull"
        | "wither_skeleton_wall_skull"
        | "zombie_head"
        | "zombie_wall_head"
        | "player_head"
        | "player_wall_head"
        | "creeper_head"
        | "creeper_wall_head"
        | "piglin_head"
        | "piglin_wall_head" => Some("minecraft:skull"),
        "sign" | "oak_sign" | "spruce_sign" | "birch_sign" | "jungle_sign" | "acacia_sign"
        | "dark_oak_sign" | "mangrove_sign" | "cherry_sign" | "bamboo_sign" | "crimson_sign"
        | "warped_sign" | "pale_oak_sign" => Some("minecraft:sign"),
        "hanging_sign"
        | "oak_hanging_sign"
        | "spruce_hanging_sign"
        | "birch_hanging_sign"
        | "jungle_hanging_sign"
        | "acacia_hanging_sign"
        | "dark_oak_hanging_sign"
        | "mangrove_hanging_sign"
        | "cherry_hanging_sign"
        | "bamboo_hanging_sign"
        | "crimson_hanging_sign"
        | "warped_hanging_sign"
        | "pale_oak_hanging_sign" => Some("minecraft:hanging_sign"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::Block;

    struct CollectingPlacer(Vec<BlockStateId>);

    impl BlockPlacer for CollectingPlacer {
        fn get_block_state(&self, _pos: &Vector3<i32>) -> BlockStateId {
            Block::AIR.default_state.id
        }

        fn set_block_state(&mut self, _pos: &Vector3<i32>, state: &BlockState) {
            self.0.push(state.id);
        }

        fn add_block_entity(&mut self, _nbt: NbtCompound) {}
    }

    #[test]
    fn structure_void_is_never_placed() {
        let mut placed_templates = 0;

        for name in all_template_names() {
            let Some(template) = get_template(name) else {
                continue;
            };

            let mut placer = CollectingPlacer(Vec::new());
            place_template(
                &mut placer,
                &template,
                Vector3::new(0, 0, 0),
                (0, 0),
                Rotation::None,
                false,
                false,
                &[],
                None,
            );

            for state_id in &placer.0 {
                assert_ne!(
                    state_id.to_block_id(),
                    Block::STRUCTURE_VOID.id,
                    "{name} placed a structure void"
                );
            }

            placed_templates += 1;
        }

        assert!(placed_templates > 0);
    }

    struct WaterPlacer {
        placed: Vec<(Vector3<i32>, BlockStateId)>,
        entities: Vec<NbtCompound>,
    }

    impl BlockPlacer for WaterPlacer {
        fn get_block_state(&self, _pos: &Vector3<i32>) -> BlockStateId {
            Block::WATER.default_state.id
        }

        fn set_block_state(&mut self, pos: &Vector3<i32>, state: &BlockState) {
            self.placed.push((*pos, state.id));
        }

        fn add_block_entity(&mut self, nbt: NbtCompound) {
            self.entities.push(nbt);
        }
    }

    fn single_block_template(entry: PaletteEntry, nbt: Option<NbtCompound>) -> StructureTemplate {
        let mut template = StructureTemplate::default();
        template.size = Vector3::new(1, 1, 1);
        template.palette = vec![entry];
        template.blocks = vec![TemplateBlock {
            pos: Vector3::new(0, 0, 0),
            state: 0,
            nbt,
        }];
        template
    }

    #[test]
    fn processors_run_before_rotation_and_waterlogging() {
        use processor::{PosRuleTest, ProcessorRule, RuleTest};
        use pumpkin_data::block_properties::{HorizontalFacing, OakStairsLikeProperties};

        let template =
            single_block_template(PaletteEntry::new("minecraft:stone".to_string()), None);
        let mut east_stairs = OakStairsLikeProperties::default(&Block::OAK_STAIRS);
        east_stairs.facing = HorizontalFacing::East;
        east_stairs.waterlogged = false;
        let east_state = BlockState::from_id(east_stairs.to_state_id(&Block::OAK_STAIRS));

        let processors = [StructureProcessor::Rule(vec![ProcessorRule {
            input_predicate: RuleTest::BlockMatch(Block::STONE.id),
            location_predicate: RuleTest::AlwaysTrue,
            position_predicate: PosRuleTest::AlwaysTrue,
            output_state: east_state,
            block_entity_modifier: None,
        }])];

        let mut placer = WaterPlacer {
            placed: Vec::new(),
            entities: Vec::new(),
        };
        place_template_with_options(
            &mut placer,
            &template,
            Vector3::new(0, 60, 0),
            (0, 0),
            Rotation::Clockwise90,
            Mirror::None,
            Vector3::new(0, 0, 0),
            false,
            true,
            &processors,
            None,
            false,
            None,
            None,
            None,
        );

        assert_eq!(placer.placed.len(), 1);
        let placed_id = placer.placed[0].1;
        assert_eq!(placed_id.to_block_id(), Block::OAK_STAIRS.id);
        let props = OakStairsLikeProperties::from_state_id(placed_id);
        assert_eq!(props.facing, HorizontalFacing::South);
        assert!(props.waterlogged);
    }

    #[test]
    fn loot_table_seed_skipped_without_template_nbt() {
        use pumpkin_util::random::{RandomGenerator, RandomImpl, legacy_rand::LegacyRand};

        let template =
            single_block_template(PaletteEntry::new("minecraft:chest".to_string()), None);
        let mut placer = CollectingPlacer(Vec::new());
        let mut rng = RandomGenerator::Legacy(LegacyRand::from_seed(42));
        let mut expected = RandomGenerator::Legacy(LegacyRand::from_seed(42));

        place_template_with_options(
            &mut placer,
            &template,
            Vector3::new(0, 64, 0),
            (0, 0),
            Rotation::None,
            Mirror::None,
            Vector3::new(0, 0, 0),
            false,
            false,
            &[],
            None,
            false,
            None,
            None,
            Some(&mut rng),
        );

        assert_eq!(rng.next_i64(), expected.next_i64());
    }

    #[test]
    fn jigsaw_final_state_air_survives_block_ignore_air() {
        use processor::IgnoredBlock;
        use pumpkin_data::Block;

        let mut nbt = NbtCompound::new();
        nbt.put_string("final_state", "minecraft:air".to_string());
        let template =
            single_block_template(PaletteEntry::new("minecraft:jigsaw".to_string()), Some(nbt));

        // Vanilla `TemplateStructurePiece.postProcess` (e.g. ruined portals): `BlockIgnore(AIR)`
        // does not drop a jigsaw block; `postProcess` sets its `final_state` (`air`) afterwards.
        let ignore_air = [StructureProcessor::BlockIgnore(vec![IgnoredBlock {
            block_id: Block::AIR.id,
            properties: None,
        }])];
        let mut placer = CollectingPlacer(Vec::new());
        place_template_with_options(
            &mut placer,
            &template,
            Vector3::new(0, 64, 0),
            (0, 0),
            Rotation::None,
            Mirror::None,
            Vector3::new(0, 0, 0),
            false,
            false,
            &ignore_air,
            None,
            false,
            None,
            None,
            None,
        );
        assert_eq!(placer.0, vec![Block::AIR.default_state.id]);

        // Vanilla `LegacySinglePoolElement`: `JigsawReplacement` runs before the trailing air skip.
        let legacy_processors = [StructureProcessor::JigsawReplacement];
        let mut legacy_placer = CollectingPlacer(Vec::new());
        place_template_with_options(
            &mut legacy_placer,
            &template,
            Vector3::new(0, 64, 0),
            (0, 0),
            Rotation::None,
            Mirror::None,
            Vector3::new(0, 0, 0),
            true,
            false,
            &legacy_processors,
            None,
            false,
            None,
            None,
            None,
        );
        assert!(legacy_placer.0.is_empty());
    }
}
