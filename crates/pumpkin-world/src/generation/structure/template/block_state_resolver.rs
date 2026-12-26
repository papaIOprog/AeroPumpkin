//! Block state resolution from template palette entries.
//!
//! This module handles converting NBT palette entries (block name + properties)
//! to the runtime block state IDs used by the world, with support for rotation
//! and mirroring transformations.

use pumpkin_data::{Block, BlockState, Mirror, Rotation};
use tracing::warn;

use super::PaletteEntry;

/// Installs a profile with one modded block, `test:spring`, for tests of
/// what a chunk keeps of a mod's blocks. Whatever test comes first installs
/// it; a process keeps one profile.
#[cfg(test)]
pub fn install_test_profile() {
    use pumpkin_data::block_properties::NoteblockInstrument;
    use pumpkin_data::block_state::{PistonBehavior, REPLACEABLE};
    use pumpkin_data::mods::{BlockEntityTypes, Blocks, Entities, Items, Modded};
    use pumpkin_data::{Block, BlockId, BlockState, BlockStateId};
    use std::collections::HashMap;

    static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INSTALLED.get_or_init(|| {
        let first = BlockStateId::COUNT;
        let state = |offset: u32| BlockState {
            id: BlockStateId::new_or_air(first + offset),
            state_flags: REPLACEABLE,
            side_flags: 0,
            instrument: NoteblockInstrument::Harp,
            luminance: 0,
            piston_behavior: PistonBehavior::Normal,
            hardness: 0.5,
            collision_shapes: &[],
            outline_shapes: &[],
            opacity: 0,
            block_entity_type: u16::MAX,
        };
        let states: &'static [BlockState] = Box::leak(vec![state(0), state(1)].into_boxed_slice());
        let id = BlockId::new_or_air(BlockId::COUNT);
        let spring: &'static Block = &*Box::leak(Box::new(Block {
            id,
            name: "test:spring",
            hardness: 0.5,
            blast_resistance: 0.5,
            map_color: 0,
            slipperiness: 0.6,
            velocity_multiplier: 1.0,
            jump_velocity_multiplier: 1.0,
            item_id: u16::MAX,
            default_state: &states[0],
            states,
            property_slots: &[],
            flammable: None,
            experience: None,
        }));
        let _ = pumpkin_data::mods::install(Modded {
            blocks: Blocks {
                by_id: vec![spring],
                states: states.iter().collect(),
                state_blocks: vec![id; 2],
                by_name: HashMap::from([("test:spring", spring)]),
                by_item: HashMap::new(),
                shapes: Vec::new(),
                props: vec![
                    &[("facing", "north"), ("size", "medium")],
                    &[("facing", "east"), ("size", "large")],
                ],
            },
            block_entity_types: BlockEntityTypes::default(),
            items: Items::default(),
            entities: Entities::default(),
            block_tags: HashMap::new(),
            entity_tags: HashMap::new(),
            item_tags: HashMap::new(),
            ..Modded::default()
        });
    });
}

/// Resolves template palette entries to block state IDs.
///
/// This resolver handles:
/// - Looking up blocks by name
/// - Applying block state properties
/// - Rotating/mirroring directional properties (facing, axis, rotation)
pub struct BlockStateResolver;

impl BlockStateResolver {
    /// Resolves a palette entry to a block state, applying rotation and mirror transforms.
    ///
    /// Returns the resolved `BlockState` or `None` if the block is not found.
    #[must_use]
    pub fn resolve(
        entry: &PaletteEntry,
        rotation: Rotation,
        mirror: Mirror,
    ) -> Option<&'static BlockState> {
        // Strip minecraft: prefix if present
        let block_name = entry.name.strip_prefix("minecraft:").unwrap_or(&entry.name);

        // Find the block
        let block = Block::from_name(&entry.name).or_else(|| Block::from_registry_key(block_name));

        let Some(block) = block else {
            warn!("Unknown block in template: {}", entry.name);
            return None;
        };

        // If no properties, return default state
        if entry.properties.is_empty() && entry.extra_properties.is_empty() {
            return Some(block.default_state);
        }

        // Transform properties for rotation/mirror using the unified vanilla logic
        let state = if block.properties(block.default_state.id).is_some() {
            let state_id = if rotation == Rotation::None && mirror == Mirror::None {
                block.from_properties(&entry.properties).to_state_id(block)
            } else {
                let transformed_props = pumpkin_data::transform_block_properties(
                    &entry.name,
                    &entry.properties,
                    rotation,
                    mirror,
                );
                block.from_properties(&transformed_props).to_state_id(block)
            };
            BlockState::from_id(state_id)
        } else {
            // A mod's states are the profile's to read; vanilla's the block's.
            let raw_pairs: Vec<(&str, &str)> = entry
                .properties
                .iter()
                .map(|p| (p.key_str(), p.value_str()))
                .chain(
                    entry
                        .extra_properties
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str())),
                )
                .collect();
            let transformed = pumpkin_data::block_rotation::transform_modded_block_properties(
                block.name,
                &raw_pairs,
                rotation,
                mirror,
            );
            let props_slice: Vec<(&str, &str)> = transformed
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            pumpkin_data::mods::state_with(block, &props_slice).unwrap_or(block.default_state)
        };

        Some(state)
    }

    /// Resolves a palette entry without any transformation.
    #[must_use]
    pub fn resolve_simple(entry: &PaletteEntry) -> Option<&'static BlockState> {
        Self::resolve(entry, Rotation::None, Mirror::None)
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::block_properties::{
        DoorHinge, DoubleBlockHalf, Facing, Half, Property, StairsShape,
    };

    use super::*;

    #[test]
    fn resolve_simple_block() {
        let entry = PaletteEntry::new("minecraft:stone".to_string());
        let state = BlockStateResolver::resolve_simple(&entry);
        assert!(state.is_some());
    }

    #[test]
    fn resolve_with_properties() {
        let entry = PaletteEntry::with_properties(
            "minecraft:oak_stairs".to_string(),
            vec![
                Property::Facing(Facing::North),
                Property::Half(Half::Bottom),
                Property::StairsShape(StairsShape::Straight),
                Property::Waterlogged(false),
            ],
        );
        let state = BlockStateResolver::resolve_simple(&entry);
        assert!(state.is_some());
    }

    #[test]
    fn rotation_transforms_facing() {
        let entry = PaletteEntry::with_properties(
            "minecraft:furnace".to_string(),
            vec![Property::Facing(Facing::North), Property::Lit(false)],
        );

        // Get state with rotation
        let rotated = BlockStateResolver::resolve(&entry, Rotation::Clockwise90, Mirror::None);
        assert!(rotated.is_some());
    }

    #[test]
    fn a_modded_block_keeps_its_properties_through_a_palette_entry() {
        install_test_profile();
        let block = Block::from_registry_key("test:spring").expect("the profile's spring");
        let entry = PaletteEntry::with_raw_properties(
            "test:spring".to_string(),
            vec![
                ("facing".to_string(), "east".to_string()),
                ("size".to_string(), "large".to_string()),
            ],
        );
        let state = BlockStateResolver::resolve_simple(&entry).expect("state");
        assert_eq!(
            pumpkin_data::mods::state_prop(state.id, "facing"),
            Some("east")
        );
        assert_eq!(
            pumpkin_data::mods::state_prop(state.id, "size"),
            Some("large")
        );
        assert_ne!(state.id, block.default_state.id);
    }

    #[test]
    fn unknown_block_returns_none() {
        let entry = PaletteEntry::new("minecraft:nonexistent_block".to_string());
        let state = BlockStateResolver::resolve_simple(&entry);
        assert!(state.is_none());
    }

    #[test]
    fn stairs_mirror_and_rotate_resolves_expected_state() {
        let entry = PaletteEntry::with_properties(
            "minecraft:oak_stairs".to_string(),
            vec![
                Property::Facing(Facing::North),
                Property::Half(Half::Bottom),
                Property::StairsShape(StairsShape::InnerLeft),
                Property::Waterlogged(false),
            ],
        );

        // Mirror LeftRight (north -> south, inner_left -> inner_right)
        // then rotate Clockwise90 (south -> west)
        let resolved =
            BlockStateResolver::resolve(&entry, Rotation::Clockwise90, Mirror::LeftRight).unwrap();

        // Compare with explicitly resolved target state
        let target_entry = PaletteEntry::with_properties(
            "minecraft:oak_stairs".to_string(),
            vec![
                Property::Facing(Facing::West),
                Property::Half(Half::Bottom),
                Property::StairsShape(StairsShape::InnerRight),
                Property::Waterlogged(false),
            ],
        );
        let expected = BlockStateResolver::resolve_simple(&target_entry).unwrap();
        assert_eq!(resolved.id, expected.id);
    }

    #[test]
    fn door_mirror_resolves_flipped_hinge() {
        let entry = PaletteEntry::with_properties(
            "minecraft:oak_door".to_string(),
            vec![
                Property::Facing(Facing::East),
                Property::DoubleBlockHalf(DoubleBlockHalf::Lower),
                Property::Hinge(DoorHinge::Left),
                Property::Open(false),
                Property::Powered(false),
            ],
        );

        // Mirror FrontBack (east -> west, hinge left -> right)
        let resolved =
            BlockStateResolver::resolve(&entry, Rotation::None, Mirror::FrontBack).unwrap();

        let target_entry = PaletteEntry::with_properties(
            "minecraft:oak_door".to_string(),
            vec![
                Property::Facing(Facing::West),
                Property::DoubleBlockHalf(DoubleBlockHalf::Lower),
                Property::Hinge(DoorHinge::Right),
                Property::Open(false),
                Property::Powered(false),
            ],
        );
        let expected = BlockStateResolver::resolve_simple(&target_entry).unwrap();
        assert_eq!(resolved.id, expected.id);
    }
}
