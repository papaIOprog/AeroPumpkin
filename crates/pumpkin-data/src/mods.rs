//! What a client's mods add to the vanilla registries. A server that
//! mirrors such a client installs a pack profile once at startup, and from
//! then on every lookup by id or by name that falls past the vanilla tables
//! ends here.
//!
//! A block id the profile does not know still resolves, to an inert
//! stand-in that keeps the id: a block from a mod the server has no profile
//! for is neither lost nor taken for another block.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

#[cfg(feature = "block")]
use crate::block_properties::COLLISION_SHAPES;
#[cfg(feature = "block")]
use crate::block_rotation::{Mirror, Rotation, transform_modded_block_properties};
#[cfg(feature = "block")]
use crate::block_state::PistonBehavior;
#[cfg(feature = "entity_type")]
use crate::entity::EntityType;
#[cfg(feature = "item")]
use crate::item::Item;
#[cfg(feature = "item")]
use crate::item_stack::ItemStack;
#[cfg(feature = "block")]
use crate::{Block, BlockId, BlockState, BlockStateId};
#[cfg(feature = "block")]
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

/// The modded registries, every table indexed by id past the vanilla one.
#[derive(Default)]
pub struct Modded {
    #[cfg(feature = "block")]
    pub blocks: Blocks,
    #[cfg(feature = "item")]
    pub items: Items,
    #[cfg(feature = "block")]
    pub block_entity_types: BlockEntityTypes,
    #[cfg(feature = "entity_type")]
    pub entities: Entities,
    /// The tags the mods put blocks in, by tag id; the blocks in each.
    #[cfg(feature = "block")]
    pub block_tags: HashMap<&'static str, Box<[BlockId]>>,
    /// The tags the mods put entity types in, by tag id; the types in each.
    #[cfg(feature = "entity_type")]
    pub entity_tags: HashMap<&'static str, Box<[u16]>>,
    /// The tags the mods put items in, by tag id; the items in each.
    #[cfg(feature = "item")]
    pub item_tags: HashMap<&'static str, Box<[u16]>>,
    /// The mods' processing recipes, in the dump's order.
    #[cfg(feature = "item")]
    pub processing: Vec<ProcessingRecipe>,
    /// Create's `create:mechanical_crafting` recipes, decoded from the dump's
    /// raw recipe payloads.
    #[cfg(feature = "item")]
    pub mechanical_crafting: Vec<MechanicalCraftingRecipe>,
    /// `minecraft:recipe_serializer` numeric ids by serializer name, for
    /// sending modded processing recipes in `CUpdateRecipes`.
    #[cfg(feature = "item")]
    pub recipe_serializers: HashMap<&'static str, i32>,
    /// The item data component types the mods add.
    #[cfg(feature = "item")]
    pub data_component_types: DataComponentTypes,
    /// `minecraft:menu` numeric ids by menu name (`create:package_port`, etc.).
    pub menu_types: HashMap<&'static str, u16>,
    /// `neoforge:entity_data_serializers` numeric ids by name (`create:carriage_data`, etc.).
    pub entity_data_serializers: HashMap<&'static str, u16>,
}

/// The item data component types a mod added to the client's registry.
#[cfg(feature = "item")]
#[derive(Default)]
pub struct DataComponentTypes {
    /// By network id, as the client's registry gives it; `None` where the
    /// id names a vanilla type or nothing.
    pub by_id: Vec<Option<&'static str>>,
    pub by_name: HashMap<&'static str, u16>,
}

/// `BlazeBurnerBlock.HeatLevel`, the `blaze` property of `create:blaze_burner`
/// and the heat a block under a basin gives.
#[cfg(feature = "item")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HeatLevel {
    None,
    Smouldering,
    Fading,
    Kindled,
    Seething,
}

#[cfg(feature = "item")]
impl HeatLevel {
    /// `HeatLevel.ordinal`.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Smouldering => 1,
            Self::Fading => 2,
            Self::Kindled => 3,
            Self::Seething => 4,
        }
    }

    /// `HeatLevel.byIndex`.
    #[must_use]
    pub const fn by_index(index: u8) -> Self {
        match index {
            1 => Self::Smouldering,
            2 => Self::Fading,
            3 => Self::Kindled,
            4 => Self::Seething,
            _ => Self::None,
        }
    }

    /// `HeatLevel.nextActiveLevel`: the next lit level round the cycle.
    #[must_use]
    pub const fn next_active_level(self) -> Self {
        Self::by_index(self.index() % 4 + 1)
    }

    /// `HeatLevel.isAtLeast`.
    #[must_use]
    pub const fn is_at_least(self, other: Self) -> bool {
        self.index() >= other.index()
    }
}

/// `HeatCondition`: the heat a mixing recipe needs under its basin.
#[cfg(feature = "item")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeatCondition {
    None,
    Heated,
    Superheated,
}

#[cfg(feature = "item")]
impl HeatCondition {
    /// `testBlazeBurner`.
    #[must_use]
    pub fn test_blaze_burner(self, level: HeatLevel) -> bool {
        match self {
            Self::Superheated => level == HeatLevel::Seething,
            Self::Heated => level != HeatLevel::None && level != HeatLevel::Smouldering,
            Self::None => true,
        }
    }
}

/// A mod's processing recipe, Create's crushing, milling and cutting: what
/// one input turns into, and how long that takes.
#[cfg(feature = "item")]
/// One `SizedFluidIngredient` of a Create processing recipe (`create:filling`,
/// `create:mixing`, `create:compacting`).
#[cfg(feature = "item")]
#[derive(Debug, Clone)]
pub struct FluidIngredient {
    /// Accepted fluid registry names (e.g. `["create:honey", "create:flowing_honey"]`).
    pub fluids: Box<[&'static str]>,
    /// Required volume in millibuckets (mB).
    pub amount: i32,
}

/// One `FluidStack` output of a Create processing recipe (`create:emptying`,
/// `create:mixing`, `create:compacting`).
#[cfg(feature = "item")]
#[derive(Debug, Clone, Copy)]
pub struct FluidResult {
    /// Output fluid registry name (e.g. `"create:chocolate"`).
    pub id: &'static str,
    /// Output volume in millibuckets (mB).
    pub amount: i32,
}

#[cfg(feature = "item")]
pub struct ProcessingRecipe {
    /// The recipe's key (`RecipeHolder#id`), e.g. `create:crushing/iron_ore`.
    pub id: &'static str,
    /// The recipe type, `create:crushing` and the like.
    pub kind: &'static str,
    /// Per slot, the items it takes; the machines read the first.
    pub ingredients: Box<[Box<[&'static Item]>]>,
    /// Fluid ingredients (`create:filling`, `create:mixing`, `create:compacting`).
    pub fluid_ingredients: Box<[FluidIngredient]>,
    /// What one input turns into, before the rolls: each stack, and the
    /// chance that each of its items comes out.
    pub results: Box<[(ItemStack, f32)]>,
    /// Fluid results (`create:emptying`, `create:mixing`, `create:compacting`).
    pub fluid_results: Box<[FluidResult]>,
    /// The ticks one input takes.
    pub time: u32,
    /// `getRequiredHeat`, which a mixing recipe is tested against under its
    /// basin; `None` for the other types.
    pub heat: HeatCondition,
    /// Whether the recipe names fluid ingredients or fluid results, which the
    /// dump's typed processing list omits (decoded from the raw bytes).
    pub has_fluids: bool,
    /// `ItemApplicationRecipe.shouldKeepHeldItem`: whether a deployer keeps
    /// its held item instead of consuming/damaging it (`create:deploying` /
    /// `create:item_application`).
    pub keep_held_item: bool,
}

/// Create's `MechanicalCraftingRecipe`: a shaped recipe of arbitrary width
/// and height run on a grid of mechanical crafters.
#[cfg(feature = "item")]
pub struct MechanicalCraftingRecipe {
    pub id: &'static str,
    pub width: usize,
    pub height: usize,
    /// Row-major `width * height` ingredient slots; an empty slice means air.
    pub ingredients: Box<[Box<[&'static Item]>]>,
    pub result: ItemStack,
    pub accept_mirrored: bool,
}

/// Blocks and block states, by ids past the vanilla ones.
#[cfg(feature = "block")]
#[derive(Default)]
pub struct Blocks {
    /// Blocks by block id.
    pub by_id: Vec<&'static Block>,
    /// Block states by state id.
    pub states: Vec<&'static BlockState>,
    /// The block each of those states belongs to, by the same index.
    pub state_blocks: Vec<BlockId>,
    pub by_name: HashMap<&'static str, &'static Block>,
    /// The block an item places, by item id.
    pub by_item: HashMap<u16, &'static Block>,
    /// The collision boxes of the mods' blocks, by shape id past the
    /// vanilla ones.
    pub shapes: Vec<BoundingBox>,
    /// The properties of each state, by the same index as `states`, as
    /// `(name, value)` in the client's order.
    pub props: Vec<&'static [(&'static str, &'static str)]>,
}

/// Items by ids past the vanilla ones; `None` where the client has none.
#[cfg(feature = "item")]
#[derive(Default)]
pub struct Items {
    pub by_id: Vec<Option<&'static Item>>,
    pub by_name: HashMap<&'static str, &'static Item>,
}

/// Entity types by ids past the vanilla ones; `None` where the client has
/// none.
/// The block entity types the mods add, by id past the vanilla ones.
#[cfg(feature = "block")]
#[derive(Default)]
pub struct BlockEntityTypes {
    pub by_id: Vec<&'static str>,
}

#[cfg(feature = "entity_type")]
#[derive(Default)]
pub struct Entities {
    pub by_id: Vec<Option<&'static EntityType>>,
    pub by_name: HashMap<&'static str, &'static EntityType>,
}

static MODDED: OnceLock<Modded> = OnceLock::new();

/// Installs the modded registries. There is one profile per server: a
/// second call is refused and hands the tables back.
pub fn install(modded: Modded) -> Result<(), Modded> {
    MODDED.set(modded)
}

/// Whether a profile is installed.
#[must_use]
pub fn is_installed() -> bool {
    MODDED.get().is_some()
}

/// Where an id lies in the tables of what the mods add: `None` for a
/// vanilla id, or one in a gap the vanilla registry left.
#[must_use]
fn past(id: u16, vanilla: usize) -> Option<usize> {
    usize::from(id).checked_sub(vanilla)
}

#[cfg(feature = "block")]
#[must_use]
fn past_state(id: u32, vanilla: usize) -> Option<usize> {
    (id as usize).checked_sub(vanilla)
}

/// How many block ids the server knows: the vanilla ones and those of the
/// installed mods.
#[cfg(feature = "block")]
#[must_use]
pub fn block_count() -> usize {
    BlockId::COUNT as usize + MODDED.get().map_or(0, |modded| modded.blocks.by_id.len())
}

/// How many block state ids the server knows: the vanilla ones and those of the
/// installed mods.
#[cfg(feature = "block")]
#[must_use]
pub fn state_count() -> usize {
    BlockStateId::COUNT as usize + MODDED.get().map_or(0, |modded| modded.blocks.states.len())
}

/// The collision box a state's shape id names: a vanilla one, or one of
/// the mods' for an id past those.
#[cfg(feature = "block")]
#[must_use]
pub(crate) fn shape(id: u16) -> BoundingBox {
    if let Some(shape) = COLLISION_SHAPES.get(usize::from(id)).copied() {
        return shape;
    }
    let known = MODDED.get().and_then(|modded| {
        modded
            .blocks
            .shapes
            .get(past(id, COLLISION_SHAPES.len())?)
            .copied()
    });
    // An id nobody names: a full block, so nothing falls through it.
    known.unwrap_or_else(|| {
        BoundingBox::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(1.0, 1.0, 1.0))
    })
}

#[cfg(feature = "block")]
pub(crate) fn block_state(id: u32) -> &'static BlockState {
    let known = MODDED.get().and_then(|modded| {
        modded
            .blocks
            .states
            .get(past_state(id, BlockStateId::COUNT as usize)?)
            .copied()
    });
    known.unwrap_or_else(|| unknown_state(id))
}

#[cfg(feature = "block")]
pub(crate) fn block_from_state(id: u32) -> BlockId {
    let known = MODDED.get().and_then(|modded| {
        modded
            .blocks
            .state_blocks
            .get(past_state(id, BlockStateId::COUNT as usize)?)
            .copied()
    });
    known.unwrap_or_else(|| unknown_block_id(id))
}

#[cfg(feature = "block")]
pub(crate) fn block_from_id(id: u16) -> &'static Block {
    let known = MODDED.get().and_then(|modded| {
        modded
            .blocks
            .by_id
            .get(past(id, BlockId::COUNT as usize)?)
            .copied()
    });
    known.unwrap_or_else(|| unknown_block(id))
}

#[cfg(feature = "block")]
pub(crate) fn block_by_name(name: &str) -> Option<&'static Block> {
    MODDED.get()?.blocks.by_name.get(name).copied()
}

#[cfg(feature = "block")]
pub(crate) fn block_by_item(item: u16) -> Option<&'static Block> {
    MODDED.get()?.blocks.by_item.get(&item).copied()
}

#[cfg(feature = "item")]
pub(crate) fn item(id: u16) -> Option<&'static Item> {
    let index = past(id, Item::COUNT as usize)?;
    MODDED.get()?.items.by_id.get(index).copied().flatten()
}

#[cfg(feature = "item")]
pub(crate) fn item_by_name(name: &str) -> Option<&'static Item> {
    MODDED.get()?.items.by_name.get(name).copied()
}

#[cfg(feature = "entity_type")]
pub(crate) fn entity(id: u16) -> Option<&'static EntityType> {
    let index = past(id, EntityType::ALL.len())?;
    MODDED.get()?.entities.by_id.get(index).copied().flatten()
}

/// The name of the block entity type an id names: a vanilla one, or a
/// mod's for an id past those; `None` where there is none.
#[cfg(feature = "block")]
#[must_use]
pub fn block_entity_type(id: u16) -> Option<&'static str> {
    MODDED
        .get()
        .and_then(|modded| {
            modded
                .block_entity_types
                .by_id
                .get(past(id, crate::block_properties::BLOCK_ENTITY_TYPES.len())?)
                .copied()
        })
        .or_else(|| {
            crate::block_properties::BLOCK_ENTITY_TYPES
                .get(usize::from(id))
                .copied()
        })
}

/// The id the clients' registry gives the block entity type `name`
/// (`namespace:path`): a vanilla one by its path, or a mod's.
#[cfg(feature = "block")]
#[must_use]
pub fn block_entity_type_id(name: &str) -> Option<u16> {
    let path = name.rsplit(':').next().unwrap_or(name);
    crate::block_properties::BLOCK_ENTITY_TYPES
        .iter()
        .position(|known| *known == path)
        .and_then(|index| u16::try_from(index).ok())
        .or_else(|| {
            let vanilla = crate::block_properties::BLOCK_ENTITY_TYPES.len();
            MODDED
                .get()?
                .block_entity_types
                .by_id
                .iter()
                .position(|known| *known == name)
                .and_then(|index| u16::try_from(vanilla + index).ok())
        })
}

#[cfg(feature = "entity_type")]
pub(crate) fn entity_by_name(name: &str) -> Option<&'static EntityType> {
    MODDED.get()?.entities.by_name.get(name).copied()
}

/// The value of the property `name` of the modded block state `state`;
/// `None` where it has no such property or is not one of the mods'.
#[cfg(feature = "block")]
#[must_use]
pub fn state_prop(state: BlockStateId, name: &str) -> Option<&'static str> {
    state_props(state)
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| *value)
}

/// The properties of a modded block state; empty for any other.
#[cfg(feature = "block")]
#[must_use]
pub fn state_props(state: BlockStateId) -> &'static [(&'static str, &'static str)] {
    MODDED
        .get()
        .and_then(|modded| {
            modded
                .blocks
                .props
                .get(past_state(state.as_u32(), BlockStateId::COUNT as usize)?)
                .copied()
        })
        .unwrap_or(&[])
}

/// The state of the modded block `block` whose properties are exactly `props`, whatever their order.
#[cfg(feature = "block")]
#[must_use]
pub fn state_with(block: &Block, props: &[(&str, &str)]) -> Option<&'static BlockState> {
    block.states.iter().find(|state| {
        let own = state_props(state.id);
        own.len() == props.len()
            && props
                .iter()
                .all(|(key, value)| own.contains(&(*key, *value)))
    })
}

/// The state a modded block's state `id` becomes under `rotation` and
/// `mirror`: vanilla's turning of the properties any block may have. `None`
/// when no state of the block has the turned properties.
#[cfg(feature = "block")]
pub(crate) fn state_rotated(
    block: &Block,
    id: BlockStateId,
    rotation: Rotation,
    mirror: Mirror,
) -> Option<&'static BlockState> {
    let props = state_props(id);
    if props.is_empty() {
        return None;
    }
    let turned = transform_modded_block_properties(block.name, props, rotation, mirror);
    if turned.is_empty() {
        return None;
    }
    block.states.iter().find(|state| {
        let own = state_props(state.id);
        own.len() == turned.len()
            && own
                .iter()
                .zip(&turned)
                .all(|((key, value), (turned_key, turned_value))| {
                    *key == turned_key && *value == turned_value
                })
    })
}

/// Whether the installed profile puts `block` in the tag `tag`
/// (`namespace:path`). Vanilla's own tags are the generated ones.
#[cfg(feature = "block")]
#[must_use]
pub fn block_has_tag(block: &Block, tag: &str) -> bool {
    MODDED.get().is_some_and(|modded| {
        modded
            .block_tags
            .get(tag)
            .is_some_and(|blocks| blocks.contains(&block.id))
    })
}

/// Whether the installed profile puts `item` in the tag `tag`
/// (`namespace:path`). Vanilla's own tags are the generated ones.
#[cfg(feature = "item")]
#[must_use]
pub fn item_has_tag(item: &Item, tag: &str) -> bool {
    MODDED.get().is_some_and(|modded| {
        modded
            .item_tags
            .get(tag)
            .is_some_and(|items| items.contains(&item.id))
    })
}

/// The first recipe of `kind` whose first ingredient takes `item`, as the
/// machines that take one find it; `None` without one.
#[cfg(feature = "item")]
#[must_use]
pub fn processing_recipe(kind: &str, item: &Item) -> Option<&'static ProcessingRecipe> {
    processing_recipes(kind, item).next()
}

/// Every recipe of `kind` whose first ingredient takes `item`, in the
/// dump's order.
#[cfg(feature = "item")]
pub fn processing_recipes<'a>(
    kind: &'a str,
    item: &'a Item,
) -> impl Iterator<Item = &'static ProcessingRecipe> + 'a {
    MODDED.get().into_iter().flat_map(move |modded| {
        modded.processing.iter().filter(move |recipe| {
            recipe.kind == kind
                && recipe
                    .ingredients
                    .first()
                    .is_some_and(|slot| slot.contains(&item))
        })
    })
}

/// Every processing recipe loaded from the pack profile, in the dump's order.
#[cfg(feature = "item")]
#[must_use]
pub fn all_processing_recipes() -> &'static [ProcessingRecipe] {
    MODDED
        .get()
        .map_or(&[], |modded| modded.processing.as_slice())
}

/// Every `create:mechanical_crafting` recipe loaded from the pack profile.
#[cfg(feature = "item")]
#[must_use]
pub fn mechanical_crafting_recipes() -> &'static [MechanicalCraftingRecipe] {
    MODDED
        .get()
        .map_or(&[], |modded| modded.mechanical_crafting.as_slice())
}

/// The client's `minecraft:recipe_serializer` numeric id for `name`, if the
/// installed profile has it.
#[cfg(feature = "item")]
#[must_use]
pub fn recipe_serializer_id(name: &str) -> Option<i32> {
    MODDED
        .get()
        .and_then(|modded| modded.recipe_serializers.get(name).copied())
}

/// The item ids in the installed profile's item tag `tag`
/// (`namespace:path`), in the dump's order; empty without a profile or the
/// tag.
#[cfg(feature = "item")]
#[must_use]
pub fn item_tag_ids(tag: &str) -> &'static [u16] {
    MODDED.get().map_or(&[], |modded| {
        modded.item_tags.get(tag).map_or(&[], |ids| &ids[..])
    })
}

/// Whether `item` is in the installed profile's item tag `tag`
/// (`namespace:path`); false without a profile.
#[cfg(feature = "item")]
#[must_use]
pub fn item_in_modded_tag(item: &Item, tag: &str) -> bool {
    item_tag_ids(tag).contains(&item.id)
}

/// The name of the mod's item data component type with this network id, as
/// an item stack on the wire names it; `None` for a vanilla type or without
/// a profile.
#[cfg(feature = "item")]
#[must_use]
pub fn data_component_type(id: u16) -> Option<&'static str> {
    MODDED
        .get()?
        .data_component_types
        .by_id
        .get(usize::from(id))
        .copied()
        .flatten()
}

/// The network id the installed profile gives the item data component type
/// `name` (`namespace:path`).
#[cfg(feature = "item")]
#[must_use]
pub fn data_component_type_id(name: &str) -> Option<u16> {
    MODDED
        .get()?
        .data_component_types
        .by_name
        .get(name)
        .copied()
}

/// The network id the installed profile gives the `minecraft:menu` type
/// `name` (`namespace:path`).
#[must_use]
pub fn menu_type_id(name: &str) -> Option<u16> {
    MODDED.get()?.menu_types.get(name).copied()
}

/// The NeoForge wire serializer id (`256 + registry_id`) for a modded
/// `neoforge:entity_data_serializers` entry (`create:carriage_data`, etc.).
#[must_use]
pub fn entity_data_serializer_wire_id(name: &str) -> Option<i32> {
    MODDED
        .get()?
        .entity_data_serializers
        .get(name)
        .map(|&id| 256 + i32::from(id))
}

/// Whether the installed profile puts the entity type in the tag `tag`.
#[cfg(feature = "entity_type")]
#[must_use]
pub fn entity_has_tag(entity_type: &EntityType, tag: &str) -> bool {
    MODDED.get().is_some_and(|modded| {
        modded
            .entity_tags
            .get(tag)
            .is_some_and(|types| types.contains(&entity_type.id))
    })
}

// A block nobody has a profile for: one stand-in state per state id, and
// one stand-in block per state, so that ids stay distinct and come back
// out unchanged. They are made on first use and never freed.
#[cfg(feature = "block")]
#[derive(Default)]
struct UnknownRegistry {
    states: HashMap<u32, &'static BlockState>,
    state_to_block: HashMap<u32, BlockId>,
    block_to_state: HashMap<u16, u32>,
    blocks: HashMap<u16, &'static Block>,
    next_block_offset: usize,
}

#[cfg(feature = "block")]
static UNKNOWN_REGISTRY: OnceLock<RwLock<UnknownRegistry>> = OnceLock::new();

#[cfg(feature = "block")]
fn unknown_registry() -> &'static RwLock<UnknownRegistry> {
    UNKNOWN_REGISTRY.get_or_init(|| RwLock::new(UnknownRegistry::default()))
}

#[cfg(feature = "block")]
fn profile_blocks() -> usize {
    MODDED.get().map_or(0, |modded| modded.blocks.by_id.len())
}

#[cfg(feature = "block")]
fn unknown_state(id: u32) -> &'static BlockState {
    let lock = unknown_registry();
    if let Ok(guard) = lock.read()
        && let Some(&state) = guard.states.get(&id)
    {
        return state;
    }
    let Ok(mut guard) = lock.write() else {
        return &Block::AIR.default_state;
    };
    *guard.states.entry(id).or_insert_with(|| {
        Box::leak(Box::new(BlockState {
            id: BlockStateId::from_raw(id),
            state_flags: 0,
            side_flags: 0,
            instrument: crate::block_properties::NoteblockInstrument::Harp,
            luminance: 0,
            piston_behavior: PistonBehavior::Normal,
            hardness: 0.0,
            collision_shapes: &[],
            outline_shapes: &[],
            opacity: 0,
            block_entity_type: u16::MAX,
        }))
    })
}

/// The block of an unknown state: one of its own past the profile's blocks,
/// so that two such blocks never pass for each other.
#[cfg(feature = "block")]
fn unknown_block_id(state: u32) -> BlockId {
    let lock = unknown_registry();
    if let Ok(guard) = lock.read()
        && let Some(&block_id) = guard.state_to_block.get(&state)
    {
        return block_id;
    }
    let Ok(mut guard) = lock.write() else {
        return BlockId::from_raw(u16::MAX);
    };
    if let Some(&block_id) = guard.state_to_block.get(&state) {
        return block_id;
    }
    let base = BlockId::COUNT as usize + profile_blocks();
    let raw = u16::try_from(base.saturating_add(guard.next_block_offset)).unwrap_or(u16::MAX);
    guard.next_block_offset = guard.next_block_offset.saturating_add(1);
    let block_id = BlockId::from_raw(raw);
    guard.state_to_block.insert(state, block_id);
    guard.block_to_state.entry(raw).or_insert(state);
    block_id
}

#[cfg(feature = "block")]
fn unknown_block(id: u16) -> &'static Block {
    let lock = unknown_registry();
    if let Ok(guard) = lock.read()
        && let Some(&block) = guard.blocks.get(&id)
    {
        return block;
    }
    let state_id = {
        let Ok(guard) = lock.read() else {
            return &Block::AIR;
        };
        guard.block_to_state.get(&id).copied().unwrap_or_else(|| {
            let vanilla = BlockId::COUNT as usize;
            BlockStateId::COUNT
                .saturating_add(usize::from(id).saturating_sub(vanilla + profile_blocks()) as u32)
        })
    };
    let first = unknown_state(state_id);
    let Ok(mut guard) = lock.write() else {
        return &Block::AIR;
    };
    *guard.blocks.entry(id).or_insert_with(|| {
        Box::leak(Box::new(Block {
            id: BlockId::from_raw(id),
            name: "pumpkin:unknown_block",
            hardness: 0.0,
            blast_resistance: 0.0,
            map_color: 0,
            slipperiness: 0.6,
            velocity_multiplier: 1.0,
            jump_velocity_multiplier: 1.0,
            item_id: u16::MAX,
            default_state: first,
            states: &[],
            property_slots: &[],
            flammable: None,
            experience: None,
        }))
    })
}

#[cfg(all(test, feature = "block"))]
mod tests {
    use super::*;
    use crate::block_state::{IS_WATERLOGGED, REPLACEABLE};

    #[test]
    fn ids_past_the_vanilla_tables_resolve() {
        let first = BlockStateId::COUNT;
        let state = |offset: u32| BlockState {
            id: BlockStateId::from_raw(first + offset),
            state_flags: if offset == 1 {
                REPLACEABLE | IS_WATERLOGGED
            } else {
                REPLACEABLE
            },
            side_flags: 0,
            instrument: crate::block_properties::NoteblockInstrument::Harp,
            luminance: offset as u8,
            piston_behavior: PistonBehavior::Normal,
            hardness: 0.5,
            collision_shapes: &[],
            outline_shapes: &[],
            opacity: 0,
            block_entity_type: u16::MAX,
        };
        let states: &'static [BlockState] = Box::leak(vec![state(0), state(1)].into_boxed_slice());
        let id = BlockId::from_raw(BlockId::COUNT);
        let slab: &'static Block = &*Box::leak(Box::new(Block {
            id,
            name: "test:slab",
            hardness: 0.5,
            blast_resistance: 0.5,
            map_color: 0,
            slipperiness: 0.6,
            velocity_multiplier: 1.0,
            jump_velocity_multiplier: 1.0,
            item_id: 1400,
            default_state: &states[0],
            states,
            property_slots: &[],
            flammable: None,
            experience: None,
        }));
        install(Modded {
            blocks: Blocks {
                by_id: vec![slab],
                states: states.iter().collect(),
                state_blocks: vec![id; 2],
                by_name: HashMap::from([("test:slab", slab)]),
                by_item: HashMap::from([(1400, slab)]),
                shapes: Vec::new(),
                // One waterloggable block's two states: dry and waterlogged.
                props: vec![
                    &[("half", "bottom"), ("waterlogged", "false")],
                    &[("half", "bottom"), ("waterlogged", "true")],
                ],
            },
            block_tags: HashMap::from([("test:sticky".into(), vec![id].into_boxed_slice())]),
            item_tags: HashMap::from([("test:brush".into(), vec![1400].into_boxed_slice())]),
            #[cfg(feature = "item")]
            data_component_types: DataComponentTypes {
                by_id: vec![None, None, None, Some("test:first_shaft")],
                by_name: HashMap::from([("test:first_shaft", 3)]),
            },
            ..Modded::default()
        })
        .ok();

        // By state id, by block id, by name and by item.
        assert_eq!(BlockStateId::from_raw(first + 1).to_state().luminance, 1);
        assert_eq!(BlockStateId::from_raw(first).to_block().name, "test:slab");
        assert_eq!(Block::from_id(id).name, "test:slab");
        assert_eq!(
            Block::from_registry_key("test:slab").map(|block| block.name),
            Some("test:slab")
        );
        assert_eq!(
            Block::from_item_id(1400).map(|block| block.name),
            Some("test:slab")
        );
        assert_eq!(block_count(), BlockId::COUNT as usize + 1);
        assert!(Block::from_registry_key("test:none").is_none());

        // An id the profile does not know keeps its id and is nobody's block.
        let unknown = BlockStateId::from_raw(first + 40);
        assert_eq!(unknown.to_state().id, unknown);
        assert_eq!(unknown.to_block().name, "pumpkin:unknown_block");
        assert_eq!(unknown.to_state().id, unknown);
        assert_ne!(
            unknown.to_block().id,
            BlockStateId::from_raw(first + 41).to_block().id
        );
        // An id past u16::MAX resolves without truncating or allocating a full u32 table.
        let high_unknown = BlockStateId::from_raw(70_000);
        assert_eq!(high_unknown.to_state().id, high_unknown);
        assert_eq!(high_unknown.to_block().name, "pumpkin:unknown_block");
        assert_ne!(
            high_unknown.to_block().id,
            BlockStateId::from_raw(70_001).to_block().id
        );
        // Vanilla ids still come from the vanilla tables.
        assert_eq!(
            Block::STONE.default_state.id.to_state().id,
            Block::STONE.default_state.id
        );

        // Properties and tags of the mods' states.
        assert_eq!(
            state_prop(BlockStateId::from_raw(first), "half"),
            Some("bottom")
        );
        assert_eq!(
            state_prop(BlockStateId::from_raw(first), "waterlogged"),
            Some("false")
        );
        assert_eq!(
            state_with(slab, &[("half", "bottom"), ("waterlogged", "true")]).map(|state| state.id),
            Some(BlockStateId::from_raw(first + 1))
        );
        assert!(state_with(slab, &[("half", "top")]).is_none());
        assert!(block_has_tag(slab, "test:sticky"));

        // A mod's waterloggable block waterlogs through the dump's properties,
        // as vanilla's do through their generated ones.
        let dry = BlockStateId::from_raw(first);
        let wet = BlockStateId::from_raw(first + 1);
        assert!(slab.is_waterloggable());
        assert!(!Block::STONE.is_waterloggable());
        assert!(!slab.is_waterlogged(dry));
        assert!(slab.is_waterlogged(wet));
        assert_eq!(slab.set_waterlogged(dry, true), Some(wet));
        assert_eq!(slab.set_waterlogged(wet, false), Some(dry));
        // Already in that state: nothing to change, as for vanilla blocks.
        assert_eq!(slab.set_waterlogged(dry, false), None);
        assert_eq!(slab.set_waterlogged(wet, true), None);
        assert!(!dry.is_waterlogged());
        assert!(wet.is_waterlogged());
        assert!(!block_has_tag(slab, "test:none"));
        assert!(!block_has_tag(&Block::STONE, "test:sticky"));
        let sheet = &Item {
            id: 1400,
            registry_key: "test:sheet",
            components: &[],
        };
        assert!(item_has_tag(sheet, "test:brush"));
        assert!(!item_has_tag(sheet, "test:none"));

        // A mod's data component is kept by its type's id and written under
        // the type's name.
        #[cfg(feature = "item")]
        {
            let first_shaft = pumpkin_nbt::tag::NbtTag::IntArray(vec![-50, 150, -318]);
            let plain = ItemStack::new(1, &Item::COBBLESTONE);
            let mut belt = plain.clone();
            assert_eq!(data_component_type(3), Some("test:first_shaft"));
            assert_eq!(data_component_type(2), None);
            assert_eq!(data_component_type_id("test:first_shaft"), Some(3));
            assert_eq!(data_component_type_id("minecraft:custom_data"), None);
            assert_eq!(belt.get_modded_component(3), None);
            belt.set_modded_component(3, first_shaft.clone());
            assert_eq!(belt.get_modded_component(3), Some(&first_shaft));
            // A stack with the component is not the stack without it.
            assert!(!belt.are_equal(&plain));
            assert!(!plain.are_equal(&belt));

            let mut compound = pumpkin_nbt::compound::NbtCompound::new();
            belt.write_item_stack(&mut compound);
            let written = compound
                .get_compound("components")
                .and_then(|components| components.get("test:first_shaft").cloned());
            assert_eq!(written, Some(first_shaft));
            let read = ItemStack::read_item_stack(&compound);
            assert!(read.is_some_and(|read| read.are_equal(&belt)));

            belt.remove_modded_component(3);
            assert_eq!(belt.get_modded_component(3), None);
            assert!(belt.are_equal(&plain));
        }
    }
}
