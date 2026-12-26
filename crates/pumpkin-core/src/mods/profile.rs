//! The pack profile: a registry dump of the clients that join, turned into
//! the tables `pumpkin_data::mods` resolves modded ids by.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use pumpkin_data::block_properties::{BLOCK_ENTITY_TYPES, COLLISION_SHAPES, NoteblockInstrument};
use pumpkin_data::block_state::{
    BURNABLE, CAN_OCCLUDE, DOWN_CENTER_SOLID, DOWN_SIDE_SOLID, EAST_SIDE_SOLID,
    HAS_ANALOG_OUTPUT_SIGNAL, HAS_RANDOM_TICKS, IS_AIR, IS_FULL_CUBE, IS_LIQUID, IS_SOLID,
    IS_SOLID_BLOCK, IS_SOLID_RENDER, IS_WATERLOGGED, NORTH_SIDE_SOLID, PistonBehavior, REPLACEABLE,
    SIDED_TRANSPARENCY, SOUTH_SIDE_SOLID, TOOL_REQUIRED, UP_CENTER_SOLID, UP_SIDE_SOLID,
    WEST_SIDE_SOLID,
};
use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::{DataComponentImpl, MaxDamageImpl, MaxStackSizeImpl};
use pumpkin_data::entity::{EntityType, MobCategory, SpawnLocation, SpawnRestriction};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::{
    BlockEntityTypes, Blocks, DataComponentTypes, Entities, FluidIngredient, FluidResult,
    HeatCondition, Items, MechanicalCraftingRecipe, Modded, ProcessingRecipe,
};
use pumpkin_data::{Block, BlockId, BlockState, BlockStateId, Flammable};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::HeightMap;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;
use serde::Deserialize;

/// The dump formats `tools/pumpkin-registry-dump` writes: 3 adds the
/// processing recipes, which a server runs without; 4 every other recipe
/// the mods add or override.
const FORMATS: [u32; 3] = [2, 3, 4];

#[derive(Deserialize)]
struct Dump {
    format: u32,
    #[allow(dead_code)]
    game: Game,
    registries: HashMap<String, Registry>,
    blocks: HashMap<String, DumpBlock>,
    #[serde(default)]
    items: HashMap<String, DumpItem>,
    #[serde(default)]
    entities: HashMap<String, DumpEntity>,
    /// The tags of blocks, entity types and items, by registry: each
    /// tag's id and the ids of its entries. Vanilla's own tags are left out.
    #[serde(default)]
    tags: HashMap<String, Vec<(String, Vec<u32>)>>,
    /// The processing recipes of the mods, in the dump's order.
    #[serde(default)]
    processing: Vec<DumpRecipe>,
    /// The mods' other recipes, in the client's order: a vanilla
    /// serializer's as JSON, any other as the bytes the client would send.
    #[serde(default)]
    recipes: Vec<DumpOtherRecipe>,
    /// The SERVER config files of the pack, by file name.
    #[serde(default, rename = "serverConfigs")]
    server_configs: Vec<String>,
}

#[derive(Deserialize)]
struct DumpOtherRecipe {
    id: String,
    serializer: String,
    #[serde(default)]
    json: Option<String>,
    #[serde(default)]
    bytes: Option<String>,
}

#[derive(Deserialize)]
struct DumpRecipe {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    ingredients: Vec<Vec<String>>,
    results: Vec<DumpResult>,
    time: u32,
    /// `heat_requirement`, which a dump of format 4 leaves out (see
    /// `mixing_heat`).
    #[serde(default)]
    heat: Option<u8>,
}

#[derive(Deserialize)]
struct DumpResult {
    item: String,
    count: u8,
    chance: f32,
}

#[derive(Deserialize)]
struct Game {
    #[allow(dead_code)]
    version: String,
}

#[derive(Deserialize)]
struct Registry {
    /// Every entry as `[id, "namespace:path"]`. Ids are as wide as the
    /// game's: registries the server does not read may count past 65535.
    entries: Vec<(u32, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DumpBlock {
    /// The first of the block's state ids; the rest follow.
    base: u32,
    /// The state a fresh placement has.
    #[serde(default)]
    default: Option<u32>,
    /// The block entity type the block holds, if any.
    #[serde(default)]
    block_entity: Option<String>,
    #[serde(default)]
    resistance: f32,
    states: Vec<DumpState>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DumpState {
    #[serde(default)]
    shape: Vec<[f64; 6]>,
    #[serde(default)]
    outline: Vec<[f64; 6]>,
    #[serde(default)]
    light: u8,
    #[serde(default)]
    opacity: u8,
    #[serde(default)]
    solid_render: bool,
    #[serde(default)]
    solid: bool,
    #[serde(default)]
    full_cube: bool,
    #[serde(default)]
    can_occlude: bool,
    #[serde(default)]
    tool_required: bool,
    #[serde(default)]
    analog: bool,
    /// Down and up.
    #[serde(default)]
    center_sturdy: Vec<bool>,
    /// Down, up, north, south, west, east.
    #[serde(default)]
    sturdy: Vec<bool>,
    #[serde(default)]
    skip: Vec<bool>,
    #[serde(default)]
    liquid: bool,
    #[serde(default)]
    air: bool,
    #[serde(default)]
    replaceable: bool,
    #[serde(default)]
    random_tick: bool,
    #[serde(default)]
    push: Option<String>,
    #[serde(default)]
    hardness: f32,
    #[serde(default)]
    map_color: u8,
    #[serde(default = "slippery")]
    friction: f32,
    #[serde(default)]
    ignite: u16,
    #[serde(default)]
    burn: u16,
    /// The state's properties, by name.
    #[serde(default)]
    props: BTreeMap<String, String>,
}

const fn slippery() -> f32 {
    0.6
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DumpItem {
    #[serde(default = "stack_of")]
    max_stack: u8,
    #[serde(default)]
    max_damage: Option<i32>,
}

const fn stack_of() -> u8 {
    64
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
struct DumpEntity {
    width: f32,
    height: f32,
    eye: f32,
    #[serde(default)]
    tracking: u32,
    #[serde(default)]
    interval: u32,
    #[serde(default)]
    fire_immune: bool,
    #[serde(default)]
    summon: bool,
    category: Option<String>,
}

/// A dump, as the server keeps it: the modded registries, the mods they
/// show content of, the server config files their clients expect, and the
/// mods' recipes.
pub(crate) struct Profile {
    pub modded: Modded,
    pub namespaces: Box<[String]>,
    pub server_configs: Box<[String]>,
    pub recipes: Box<[ModdedRecipe]>,
    /// How many of the dump's blocks have more states than a world can
    /// hold; those stay unknown to the server.
    pub unfitted: usize,
}

/// The last block state id a world can hold.
const LAST_STATE: u32 = u16::MAX as u32;

/// An id the server can hold, or `None` past the last one.
const fn fitted(id: u32) -> Option<u16> {
    if id <= LAST_STATE {
        Some(id as u16)
    } else {
        None
    }
}

/// Reads the dump at `path`. The dump's vanilla ids must agree with the
/// server's, or the dump is from another game version and is refused.
pub(crate) fn load(path: &Path) -> Result<Profile, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let dump: Dump = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not a registry dump: {error}", path.display()))?;
    if !FORMATS.contains(&dump.format) {
        return Err(format!(
            "dump format {} is not one of the {} this server reads",
            dump.format,
            FORMATS
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    check_vanilla(&dump)?;
    let block_ids = ids_of(&dump, "minecraft:block")?;
    let types = ids_of(&dump, "minecraft:block_entity_type")?;
    let namespaces = namespaces(&dump);
    let (fitted_blocks, unfitted) = modded_blocks(&dump, &block_ids)?;
    let items = items(&dump)?;
    let modded = Modded {
        blocks: blocks(&dump, &block_ids, &types, &fitted_blocks)?,
        block_entity_types: BlockEntityTypes {
            by_id: block_entity_types(&types, &fitted_blocks)?,
        },
        processing: processing(&dump, &items)?,
        mechanical_crafting: mechanical_crafting(&dump, &items),
        recipe_serializers: recipe_serializers(&dump),
        data_component_types: data_component_types(&dump),
        menu_types: menu_types(&dump),
        entity_data_serializers: entity_data_serializers(&dump),
        entities: entities(&dump)?,
        block_tags: tags(&dump, "block", BlockId::new_or_air, BlockId::COUNT)?,
        entity_tags: tags(&dump, "entity_type", |id| id, EntityType::ALL.len() as u16)?,
        item_tags: tags(&dump, "item", |id| id, Item::COUNT)?,
        items,
    };
    Ok(Profile {
        modded,
        namespaces,
        recipes: other_recipes(&dump),
        server_configs: dump.server_configs.into_boxed_slice(),
        unfitted,
    })
}

/// A recipe of the dump's `recipes`, the way the server uses it.
pub(crate) enum ModdedRecipe {
    /// A vanilla serializer's recipe: the JSON its serializer wrote, which
    /// has no `type` of its own, and that serializer's id.
    Json {
        id: String,
        serializer: String,
        json: String,
    },
    /// A mod's own serializer: the client's bytes for `CUpdateRecipes`.
    Forwarded {
        id: String,
        serializer: String,
        payload: Box<[u8]>,
    },
}

fn other_recipes(dump: &Dump) -> Box<[ModdedRecipe]> {
    dump.recipes
        .iter()
        .filter_map(|recipe| {
            if let Some(json) = &recipe.json {
                return Some(ModdedRecipe::Json {
                    id: recipe.id.clone(),
                    serializer: recipe.serializer.clone(),
                    json: json.clone(),
                });
            }
            let payload = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                recipe.bytes.as_deref()?.as_bytes(),
            )
            .ok()?;
            Some(ModdedRecipe::Forwarded {
                id: recipe.id.clone(),
                serializer: recipe.serializer.clone(),
                payload: payload.into_boxed_slice(),
            })
        })
        .collect()
}

/// The dump's registry `name`, as id and name pairs.
fn entries<'a>(dump: &'a Dump, name: &str) -> Result<&'a [(u32, String)], String> {
    dump.registries
        .get(name)
        .map(|registry| registry.entries.as_slice())
        .ok_or_else(|| format!("dump has no {name} registry"))
}

fn ids_of<'a>(dump: &'a Dump, name: &str) -> Result<HashMap<&'a str, u32>, String> {
    Ok(entries(dump, name)?
        .iter()
        .map(|(id, name)| (name.as_str(), *id))
        .collect())
}

/// The mods the dump shows content of, in the order their first entries
/// appear: the namespace of every block, item and entity type.
fn namespaces(dump: &Dump) -> Box<[String]> {
    let mut found: Vec<String> = Vec::new();
    for name in ["minecraft:block", "minecraft:item", "minecraft:entity_type"]
        .into_iter()
        .filter_map(|registry| dump.registries.get(registry))
        .flat_map(|registry| registry.entries.iter().map(|(_, name)| name))
    {
        if let Some((namespace, _)) = name.split_once(':')
            && namespace != "minecraft"
            && !found.iter().any(|known: &String| known == namespace)
        {
            found.push(namespace.to_owned());
        }
    }
    found.into_boxed_slice()
}

/// The text, kept for as long as the server runs.
fn leaked(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// `namespace:path` of the vanilla namespace without its namespace, as the
/// server's tables name it.
fn bare(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

/// Vanilla ids are fixed: a dump that disagrees with the server's tables
/// was made with another version of the game.
fn check_vanilla(dump: &Dump) -> Result<(), String> {
    let mut wrong: Vec<String> = Vec::new();
    for (id, name) in entries(dump, "minecraft:block")? {
        if let Some(id) = fitted(*id)
            && usize::from(id) < BlockId::COUNT as usize
        {
            let known = Block::from_id(BlockId::new_or_air(id));
            if known.name != bare(name) {
                wrong.push(format!(
                    "block {id} is {name} there and {} here",
                    known.name
                ));
            }
        }
    }
    for (id, name) in entries(dump, "minecraft:item")? {
        if let Some(known) = fitted(*id).and_then(Item::from_id)
            && known.registry_key != bare(name)
        {
            wrong.push(format!(
                "item {id} is {name} there and {} here",
                known.registry_key
            ));
        }
    }
    for (id, name) in entries(dump, "minecraft:entity_type")? {
        if let Some(known) = fitted(*id).and_then(EntityType::from_raw)
            && known.resource_name != bare(name)
        {
            wrong.push(format!(
                "entity type {id} is {name} there and {} here",
                known.resource_name
            ));
        }
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} vanilla ids disagree with this server's, among them {}; \
             the dump is from another version of the game",
            wrong.len(),
            wrong[0]
        ))
    }
}

/// The dump's blocks past the vanilla ones, by their first state id.
type DumpBlocks<'a> = Vec<(&'a str, &'a DumpBlock)>;

/// The dump's blocks past the vanilla ones, by their first state id, and
/// how many come after them: the ones whose states would run past the last
/// state a world can hold, which stay unknown.
fn modded_blocks<'a>(
    dump: &'a Dump,
    block_ids: &HashMap<&str, u32>,
) -> Result<(DumpBlocks<'a>, usize), String> {
    let mut found: DumpBlocks<'_> = dump
        .blocks
        .iter()
        .filter(|(name, _)| {
            block_ids
                .get(name.as_str())
                .is_none_or(|id| *id >= u32::from(BlockId::COUNT))
        })
        .map(|(name, block)| (name.as_str(), block))
        .collect();
    found.sort_by_key(|(_, block)| block.base);
    // The mods' ids follow the vanilla ones without a gap, in the dump's
    // tables as in the client's registries.
    let vanilla_blocks = BlockId::COUNT as usize;
    let mut next_state = BlockStateId::COUNT;
    for (index, (name, block)) in found.iter().enumerate() {
        if block.base != next_state {
            return Err(format!(
                "the states of {name} start at {} where {next_state} was expected",
                block.base
            ));
        }
        let id = block_ids[name];
        let next_block = vanilla_blocks + index;
        if id as usize != next_block {
            return Err(format!(
                "block {name} has id {id} where {next_block} was expected"
            ));
        }
        let Some(last) = block.base.checked_add(block.states.len() as u32) else {
            let unfitted = found.len() - index;
            let _rest = found.split_off(index);
            return Ok((found, unfitted));
        };
        if fitted(id).is_none() {
            let unfitted = found.len() - index;
            let _rest = found.split_off(index);
            return Ok((found, unfitted));
        }
        next_state = last;
    }
    Ok((found, 0))
}

fn blocks(
    dump: &Dump,
    block_ids: &HashMap<&str, u32>,
    types: &HashMap<&str, u32>,
    found: &DumpBlocks<'_>,
) -> Result<Blocks, String> {
    let item_ids = ids_of(dump, "minecraft:item")?;
    let mut shapes = Shapes::default();
    let mut built: Vec<&'static Block> = Vec::with_capacity(found.len());
    let mut states = Vec::new();
    let mut state_blocks = Vec::new();
    let mut props = Vec::new();
    for (name, dumped) in found {
        let id = fitted(block_ids[name]).unwrap_or(u16::MAX);
        if dumped.states.is_empty() {
            return Err(format!("block {name} has no states"));
        }
        let kind = dumped
            .block_entity
            .as_deref()
            .and_then(|kind| types.get(kind).copied())
            .and_then(fitted)
            .unwrap_or(u16::MAX);
        let blaze_heater = (*name == "create:blaze_burner")
            .then(|| types.get("create:blaze_heater").copied().and_then(fitted))
            .flatten()
            .unwrap_or(u16::MAX);
        let values: Vec<BlockState> = dumped
            .states
            .iter()
            .enumerate()
            .map(|(offset, state)| {
                let id = BlockStateId::new_or_air(dumped.base + offset as u32);
                state_of(
                    id,
                    state,
                    state_entity_type(state, kind, blaze_heater),
                    &mut shapes,
                )
            })
            .collect();
        let properties: Vec<&'static [(&'static str, &'static str)]> = dumped
            .states
            .iter()
            .map(|state| {
                let props: Box<[_]> = state
                    .props
                    .iter()
                    .map(|(name, value)| (leaked(name), leaked(value)))
                    .collect();
                if props.is_empty() {
                    &[]
                } else {
                    &*Box::leak(props)
                }
            })
            .collect();
        props.extend(properties);
        let states_of: &'static [BlockState] = Box::leak(values.into_boxed_slice());
        let owned: Vec<&'static BlockState> = states_of.iter().collect();
        let default = dumped
            .default
            .and_then(|default| {
                owned
                    .get(usize::try_from(default.saturating_sub(dumped.base)).unwrap_or(usize::MAX))
                    .copied()
            })
            .unwrap_or(owned[0]);
        let first = &dumped.states[0];
        built.push(&*Box::leak(Box::new(Block {
            id: BlockId::new_or_air(id),
            name: leaked(name),
            hardness: first.hardness,
            blast_resistance: dumped.resistance,
            map_color: first.map_color,
            slipperiness: first.friction,
            velocity_multiplier: 1.0,
            jump_velocity_multiplier: 1.0,
            item_id: item_ids
                .get(*name)
                .copied()
                .and_then(fitted)
                .unwrap_or(u16::MAX),
            default_state: default,
            states: states_of,
            property_slots: &[],
            flammable: (first.ignite > 0 || first.burn > 0).then_some(Flammable {
                spread_chance: first.ignite.min(u8::MAX as u16) as u8,
                burn_chance: first.burn.min(u8::MAX as u16) as u8,
            }),
            experience: None,
        })));
        states.extend(owned.iter().copied());
        state_blocks.extend(std::iter::repeat_n(BlockId::new_or_air(id), owned.len()));
    }
    let by_name: HashMap<&str, &Block> = built.iter().map(|block| (block.name, *block)).collect();
    let by_item = block_items(&built, &by_name, &item_ids, fitted);
    Ok(Blocks {
        by_name,
        by_id: built,
        states,
        state_blocks,
        by_item,
        shapes: shapes.owned,
        props,
    })
}

/// `BlazeBurnerBlock.newBlockEntity` returns null for `blaze=none`, so the
/// dump records no block entity on its default state; only lit burner states
/// carry `create:blaze_heater`.
fn state_entity_type(state: &DumpState, default_kind: u16, blaze_heater: u16) -> u16 {
    if blaze_heater != u16::MAX
        && state
            .props
            .get("blaze")
            .is_some_and(|level| level != "none")
    {
        blaze_heater
    } else if state.props.get("entity").is_some_and(|v| v == "false")
        || state.props.get("turn").is_some_and(|v| v == "false")
    {
        u16::MAX
    } else {
        default_kind
    }
}

/// Items mapped to the blocks they place, including items whose name differs
/// from the block's (`OTHER_NAME_BLOCK_ITEMS`).
fn block_items(
    built: &[&'static Block],
    by_name: &HashMap<&str, &'static Block>,
    item_ids: &HashMap<&str, u32>,
    fitted: impl Fn(u32) -> Option<u16>,
) -> HashMap<u16, &'static Block> {
    let mut by_item: HashMap<u16, &'static Block> = built
        .iter()
        .filter(|block| block.item_id != u16::MAX)
        .map(|block| (block.item_id, *block))
        .collect();
    for (item, block) in OTHER_NAME_BLOCK_ITEMS {
        if let Some(item_id) = item_ids.get(item).copied().and_then(&fitted)
            && let Some(block) = by_name.get(block)
        {
            by_item.insert(item_id, block);
        }
    }
    by_item
}

/// A mod's items that place a block of another name: Create's empty blaze
/// burner places `create:blaze_burner` without a blaze in it.
const OTHER_NAME_BLOCK_ITEMS: [(&str, &str); 1] =
    [("create:empty_blaze_burner", "create:blaze_burner")];

/// The dump's tags of the registry `registry`: each tag's id and the
/// entries in it, each id through `of`. Vanilla's own
/// tags are the server's already, except for the mods' entries in them:
/// those are kept, with the vanilla ids `vanilla` and below left out.
fn tags<T>(
    dump: &Dump,
    registry: &str,
    of: impl Fn(u16) -> T,
    vanilla: u16,
) -> Result<HashMap<&'static str, Box<[T]>>, String> {
    let Some(dumped) = dump.tags.get(registry) else {
        return Ok(HashMap::new());
    };
    let mut known: HashSet<&str> = HashSet::new();
    let mut tags = HashMap::with_capacity(dumped.len());
    for (tag, entries) in dumped {
        if !known.insert(tag.as_str()) {
            return Err(format!("dump lists the tag {tag} twice"));
        }
        let modded = |id: u32| id >= u32::from(vanilla);
        let kept: Box<[T]> = if tag.starts_with("minecraft:") {
            entries
                .iter()
                .filter(|id| modded(**id))
                .filter_map(|id| fitted(*id))
                .map(&of)
                .collect()
        } else {
            entries
                .iter()
                .filter_map(|id| fitted(*id))
                .map(&of)
                .collect()
        };
        if !kept.is_empty() {
            tags.insert(leaked(tag), kept);
        }
    }
    Ok(tags)
}

/// One state of a modded block, from what the game reported of it.
fn state_of(
    id: BlockStateId,
    dumped: &DumpState,
    entity_type: u16,
    shapes: &mut Shapes,
) -> BlockState {
    /// The side flags in dump order: down, up, north, south, west, east.
    const SIDES: [u8; 6] = [
        DOWN_SIDE_SOLID,
        UP_SIDE_SOLID,
        NORTH_SIDE_SOLID,
        SOUTH_SIDE_SOLID,
        WEST_SIDE_SOLID,
        EAST_SIDE_SOLID,
    ];
    let mut flags = 0;
    // A block that collides is not air to the server, whatever the client
    // calls it (Create's crushing wheel controller is air that collides).
    for (on, flag) in [
        (dumped.air && dumped.shape.is_empty(), IS_AIR),
        (dumped.burn > 0, BURNABLE),
        (dumped.tool_required, TOOL_REQUIRED),
        (dumped.skip.iter().any(|skip| *skip), SIDED_TRANSPARENCY),
        (dumped.replaceable, REPLACEABLE),
        (dumped.liquid, IS_LIQUID),
        (dumped.solid, IS_SOLID),
        (dumped.solid, IS_SOLID_BLOCK),
        (dumped.full_cube, IS_FULL_CUBE),
        (dumped.random_tick, HAS_RANDOM_TICKS),
        (dumped.solid_render, IS_SOLID_RENDER),
        (dumped.can_occlude, CAN_OCCLUDE),
        (dumped.analog, HAS_ANALOG_OUTPUT_SIGNAL),
        (
            dumped.props.get("waterlogged").is_some_and(|v| v == "true"),
            IS_WATERLOGGED,
        ),
    ] {
        if on {
            flags |= flag;
        }
    }
    let mut sides = 0;
    for (index, side) in SIDES.iter().enumerate() {
        if dumped
            .sturdy
            .get(index)
            .copied()
            .unwrap_or(dumped.full_cube)
        {
            sides |= side;
        }
    }
    for (index, side) in [DOWN_CENTER_SOLID, UP_CENTER_SOLID].into_iter().enumerate() {
        if dumped
            .center_sturdy
            .get(index)
            .copied()
            .unwrap_or(dumped.full_cube)
        {
            sides |= side;
        }
    }
    BlockState {
        id,
        state_flags: flags,
        side_flags: sides,
        instrument: NoteblockInstrument::Harp,
        luminance: dumped.light,
        piston_behavior: match dumped.push.as_deref() {
            Some("destroy") => PistonBehavior::Destroy,
            Some("block") => PistonBehavior::Block,
            Some("ignore") => PistonBehavior::Ignore,
            Some("push_only") => PistonBehavior::PushOnly,
            _ => PistonBehavior::Normal,
        },
        hardness: dumped.hardness,
        collision_shapes: shapes.ids(&dumped.shape),
        outline_shapes: shapes.ids(&dumped.outline),
        opacity: dumped.opacity,
        block_entity_type: entity_type,
    }
}

/// The block entity types the mods add, named by their id past the vanilla
/// ones; empty where the dump has no type for an id.
fn block_entity_types(
    types: &HashMap<&str, u32>,
    blocks: &DumpBlocks<'_>,
) -> Result<Vec<&'static str>, String> {
    let vanilla = BLOCK_ENTITY_TYPES.len();
    let mut named: Vec<&'static str> = Vec::new();
    for (&kind, &id) in types {
        let Some(index) = usize::try_from(id)
            .ok()
            .and_then(|id| id.checked_sub(vanilla))
        else {
            continue;
        };
        if named.len() <= index {
            named.resize(index + 1, "");
        }
        if named[index].is_empty() {
            named[index] = leaked(kind);
        }
    }
    for (_, block) in blocks {
        let Some(kind) = block.block_entity.as_deref() else {
            continue;
        };
        let id = types
            .get(kind)
            .copied()
            .ok_or_else(|| format!("dump has no block entity type {kind}"))?;
        if usize::try_from(id)
            .ok()
            .and_then(|id| id.checked_sub(vanilla))
            .is_none()
        {
            return Err(format!("block entity type {kind} is a vanilla one here"));
        }
    }
    Ok(named)
}

fn items(dump: &Dump) -> Result<Items, String> {
    let vanilla = usize::from(Item::COUNT);
    let mut by_id: Vec<Option<&'static Item>> = Vec::new();
    let mut by_name = HashMap::new();
    for (id, name) in entries(dump, "minecraft:item")? {
        let Some(id) = fitted(*id).filter(|id| usize::from(*id) >= vanilla) else {
            continue;
        };
        let Some(dumped) = dump.items.get(name) else {
            return Err(format!("dump has no data for item {name}"));
        };
        let mut components: Vec<(DataComponent, &'static dyn DataComponentImpl)> = Vec::new();
        // Vanilla's items all say how high they stack, 64 included; a
        // stack without the component does not stack at all.
        components.push((
            DataComponent::MaxStackSize,
            Box::leak(
                MaxStackSizeImpl {
                    size: dumped.max_stack,
                }
                .to_dyn(),
            ),
        ));
        if let Some(max_damage) = dumped.max_damage {
            components.push((
                DataComponent::MaxDamage,
                Box::leak(MaxDamageImpl { max_damage }.to_dyn()),
            ));
        }
        let item: &'static Item = &*Box::leak(Box::new(Item {
            id,
            registry_key: leaked(name),
            components: Box::leak(components.into_boxed_slice()),
        }));
        while by_id.len() < usize::from(id) - vanilla + 1 {
            by_id.push(None);
        }
        by_id[usize::from(id) - vanilla] = Some(item);
        by_name.insert(item.registry_key, item);
    }
    Ok(Items { by_id, by_name })
}

/// The dump's processing recipes, their items and fluids resolved against
/// vanilla's and the modded ones (including `create:filling` and
/// `create:emptying` decoded directly from raw recipe bytes).
fn processing(dump: &Dump, items: &Items) -> Result<Vec<ProcessingRecipe>, String> {
    let item_of = |recipe: &DumpRecipe, name: &str| {
        items
            .by_name
            .get(name)
            .copied()
            .or_else(|| Item::from_registry_key(name))
            .ok_or_else(|| format!("recipe {} names item {name} the dump has no", recipe.id))
    };
    let fluid_names = fluid_registry_names(dump);
    let mut recipes = Vec::with_capacity(dump.processing.len() + 16);
    for dumped in &dump.processing {
        let mut ingredients = Vec::with_capacity(dumped.ingredients.len());
        for slot in &dumped.ingredients {
            let mut items = Vec::with_capacity(slot.len());
            for name in slot {
                items.push(item_of(dumped, name)?);
            }
            ingredients.push(items.into_boxed_slice());
        }
        let mut results = Vec::with_capacity(dumped.results.len());
        for result in &dumped.results {
            results.push((
                ItemStack::new(result.count, item_of(dumped, &result.item)?),
                result.chance,
            ));
        }
        let extras = processing_extras(
            dump,
            &dumped.kind,
            &dumped.id,
            results.is_empty(),
            &fluid_names,
        );
        recipes.push(ProcessingRecipe {
            id: leaked(&dumped.id),
            kind: leaked(&dumped.kind),
            ingredients: ingredients.into_boxed_slice(),
            fluid_ingredients: extras.fluid_ingredients.into_boxed_slice(),
            results: results.into_boxed_slice(),
            fluid_results: extras.fluid_results.into_boxed_slice(),
            time: dumped.time,
            heat: dumped.heat.map_or(extras.heat, heat_condition),
            has_fluids: extras.has_fluids,
            keep_held_item: extras.keep_held_item,
        });
    }
    // Also decode `create:filling` and `create:emptying` directly from raw bytes.
    let item_by_id = |id: u32| -> Option<&'static Item> {
        let id = u16::try_from(id).ok()?;
        if id < Item::COUNT {
            Item::from_id(id)
        } else {
            items
                .by_id
                .get(usize::from(id - Item::COUNT))
                .copied()
                .flatten()
        }
    };
    for entry in &dump.recipes {
        if !matches!(
            entry.serializer.as_str(),
            "create:filling" | "create:emptying"
        ) {
            continue;
        }
        let Some(raw) = entry.bytes.as_deref().and_then(|b64| {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.as_bytes()).ok()
        }) else {
            continue;
        };
        if let Some(decoded) = decode_full_processing(
            &entry.id,
            &entry.serializer,
            &raw,
            &item_by_id,
            &fluid_names,
        ) {
            recipes.push(decoded);
        }
    }
    Ok(recipes)
}

fn fluid_registry_names(dump: &Dump) -> HashMap<u32, &'static str> {
    dump.registries
        .get("minecraft:fluid")
        .map(|reg| {
            reg.entries
                .iter()
                .map(|(id, name)| (*id, leaked(name)))
                .collect()
        })
        .unwrap_or_default()
}

struct ProcessingExtras {
    heat: HeatCondition,
    has_fluids: bool,
    keep_held_item: bool,
    fluid_ingredients: Vec<FluidIngredient>,
    fluid_results: Vec<FluidResult>,
}

const fn heat_condition(heat: u8) -> HeatCondition {
    match heat {
        1 => HeatCondition::Heated,
        2 => HeatCondition::Superheated,
        _ => HeatCondition::None,
    }
}

/// Reads the fields a format-4 dump's typed processing entry leaves out:
/// `HeatCondition`, fluid ingredients/results for basin recipes, and
/// `keep_held_item` for deploying / item application recipes.
fn processing_extras(
    dump: &Dump,
    kind: &str,
    id: &str,
    empty_item_results: bool,
    fluid_names: &HashMap<u32, &'static str>,
) -> ProcessingExtras {
    let raw_bytes = |id: &str| {
        dump.recipes
            .iter()
            .find(|recipe| recipe.id == id)
            .and_then(|recipe| recipe.bytes.as_deref())
            .and_then(|raw| {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, raw.as_bytes())
                    .ok()
            })
    };
    if matches!(kind, "create:deploying" | "create:item_application") {
        let keep = raw_bytes(id).and_then(|bytes| bytes.last().copied()) == Some(1);
        return ProcessingExtras {
            heat: HeatCondition::None,
            has_fluids: false,
            keep_held_item: keep,
            fluid_ingredients: Vec::new(),
            fluid_results: Vec::new(),
        };
    }
    if !matches!(kind, "create:mixing" | "create:compacting") {
        return ProcessingExtras {
            heat: HeatCondition::None,
            has_fluids: false,
            keep_held_item: false,
            fluid_ingredients: Vec::new(),
            fluid_results: Vec::new(),
        };
    }
    let Some(bytes) = raw_bytes(id) else {
        return ProcessingExtras {
            heat: HeatCondition::None,
            has_fluids: empty_item_results,
            keep_held_item: false,
            fluid_ingredients: Vec::new(),
            fluid_results: Vec::new(),
        };
    };
    let heat = heat_condition(bytes.last().copied().unwrap_or(0));
    let (fluid_ingredients, fluid_results) =
        decode_processing_fluids(&bytes, fluid_names).unwrap_or_default();
    let has_fluids =
        !fluid_ingredients.is_empty() || !fluid_results.is_empty() || empty_item_results;
    ProcessingExtras {
        heat,
        has_fluids,
        keep_held_item: false,
        fluid_ingredients,
        fluid_results,
    }
}

/// The most entries a recipe list may hold: Create's widest recipe is far below.
const MAX_RECIPE_LIST: u32 = 64;

/// `FluidIngredient.decode`: a non-negative count of `FluidStack`s, or `-1`
/// followed by the `neoforge:fluid_ingredient_type` dispatch (`type` varint,
/// then the type's NBT). Returns the fluid names the ingredient accepts.
fn read_fluid_ingredient(
    bytes: &[u8],
    at: &mut usize,
    fluid_names: &HashMap<u32, &'static str>,
) -> Option<Vec<&'static str>> {
    let size = read_varint(bytes, at)?;
    if size == u32::MAX {
        // `ByteBufCodecs.registry`: the ingredient type's registry id.
        let kind = read_varint(bytes, at)?;
        let nbt = read_nbt_blob(bytes, at)?;
        return match kind {
            // `neoforge:single` / `neoforge:components`: `{ fluid: "id", ... }`.
            0 | 4 => {
                let name = nbt.get_string("fluid")?;
                fluid_names
                    .values()
                    .copied()
                    .find(|f| *f == name)
                    .map(|f| vec![f])
            }
            // `neoforge:tag`: `{ tag: "ns:path" }`. The dump carries no fluid
            // tags, so Create's three `c:` fluid tags are listed here.
            1 => {
                let tag = nbt.get_string("tag")?;
                let members: &[&str] = match tag {
                    "c:honey" => &["create:honey", "create:flowing_honey"],
                    "c:chocolate" => &["create:chocolate", "create:flowing_chocolate"],
                    "c:milk" => &["minecraft:milk", "minecraft:flowing_milk"],
                    _ => &[],
                };
                Some(
                    members
                        .iter()
                        .filter_map(|m| fluid_names.values().copied().find(|f| *f == *m))
                        .collect(),
                )
            }
            _ => Some(Vec::new()),
        };
    }
    if size > MAX_RECIPE_LIST {
        return None;
    }
    let mut fluids = Vec::with_capacity(size as usize);
    for _ in 0..size {
        // `FluidStack.OPTIONAL_STREAM_CODEC`: amount, then the fluid holder.
        let amount = read_varint(bytes, at)?;
        let fluid_id = read_varint(bytes, at)?;
        let added = read_varint(bytes, at)?;
        let removed = read_varint(bytes, at)?;
        if added != 0 || removed != 0 || amount == 0 {
            continue;
        }
        if let Some(&name) = fluid_names.get(&fluid_id) {
            fluids.push(name);
        }
    }
    Some(fluids)
}

/// `ByteBufCodecs.COMPOUND_TAG`: a varint byte length, then raw unnamed NBT.
fn read_nbt_blob(bytes: &[u8], at: &mut usize) -> Option<NbtCompound> {
    let len = usize::try_from(read_varint(bytes, at)?).ok()?;
    if len > 64 * 1024 {
        return None;
    }
    let end = at.checked_add(len)?;
    let blob = bytes.get(*at..end)?;
    let mut cursor = std::io::Cursor::new(blob);
    let mut reader = pumpkin_nbt::deserializer::NbtReadHelperJava::new(&mut cursor);
    let doc = pumpkin_nbt::Nbt::read_unnamed(&mut reader).ok()?;
    *at = end;
    Some(doc.root_tag)
}

/// Decodes fluid ingredients and fluid results from `ProcessingRecipeParams` bytes.
fn decode_processing_fluids(
    bytes: &[u8],
    fluid_names: &HashMap<u32, &'static str>,
) -> Option<(Vec<FluidIngredient>, Vec<FluidResult>)> {
    let mut at = 0;
    // Skip NonNullList<Ingredient>.
    let item_ings = read_varint(bytes, &mut at)?;
    if item_ings > MAX_RECIPE_LIST {
        return None;
    }
    for _ in 0..item_ings {
        let stacks = read_varint(bytes, &mut at)?;
        if stacks > MAX_RECIPE_LIST {
            return None;
        }
        for _ in 0..stacks {
            let _count = read_varint(bytes, &mut at)?;
            let _item = read_varint(bytes, &mut at)?;
            let added = read_varint(bytes, &mut at)?;
            let removed = read_varint(bytes, &mut at)?;
            if added != 0 || removed != 0 {
                return None;
            }
        }
    }
    // Read NonNullList<SizedFluidIngredient>.
    let fluid_ings_count = read_varint(bytes, &mut at)?;
    if fluid_ings_count > MAX_RECIPE_LIST {
        return None;
    }
    let mut fluid_ingredients = Vec::with_capacity(fluid_ings_count as usize);
    for _ in 0..fluid_ings_count {
        let fluids = read_fluid_ingredient(bytes, &mut at, fluid_names)?;
        let amount = i32::try_from(read_varint(bytes, &mut at)?).ok()?;
        fluid_ingredients.push(FluidIngredient {
            fluids: fluids.into_boxed_slice(),
            amount,
        });
    }
    // Skip NonNullList<ProcessingOutput>.
    let item_outs = read_varint(bytes, &mut at)?;
    if item_outs > MAX_RECIPE_LIST {
        return None;
    }
    for _ in 0..item_outs {
        let _item = read_varint(bytes, &mut at)?;
        let added = read_varint(bytes, &mut at)?;
        let removed = read_varint(bytes, &mut at)?;
        if added != 0 || removed != 0 {
            return None;
        }
        let _has_compat = *bytes.get(at)?;
        at += 1;
        let _count = read_varint(bytes, &mut at)?;
        let _has_compat2 = *bytes.get(at)?;
        at += 1;
        let _has_chance_tag = *bytes.get(at)?;
        at += 1;
        at = at.checked_add(4)?; // float chance
        if at > bytes.len() {
            return None;
        }
    }
    let fluid_results = read_fluid_results(bytes, &mut at, fluid_names)?;
    Some((fluid_ingredients, fluid_results))
}

/// `NonNullList<FluidStack>`: `amount`, then the fluid holder and an empty
/// component patch (`added`/`removed` counts).
fn read_fluid_results(
    bytes: &[u8],
    at: &mut usize,
    fluid_names: &HashMap<u32, &'static str>,
) -> Option<Vec<FluidResult>> {
    let count = read_varint(bytes, at)?;
    if count > MAX_RECIPE_LIST {
        return None;
    }
    let mut results = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let amount = i32::try_from(read_varint(bytes, at)?).ok()?;
        if amount == 0 {
            continue;
        }
        let fluid_id = read_varint(bytes, at)?;
        let added = read_varint(bytes, at)?;
        let removed = read_varint(bytes, at)?;
        if added != 0 || removed != 0 {
            return None;
        }
        if let Some(&name) = fluid_names.get(&fluid_id) {
            results.push(FluidResult { id: name, amount });
        }
    }
    Some(results)
}

/// Decodes a complete `ProcessingRecipe` (`create:filling` / `create:emptying`)
/// from raw `ProcessingRecipeParams` network bytes.
fn decode_full_processing(
    id: &str,
    kind: &str,
    bytes: &[u8],
    item_by_id: &impl Fn(u32) -> Option<&'static Item>,
    fluid_names: &HashMap<u32, &'static str>,
) -> Option<ProcessingRecipe> {
    let mut at = 0;
    let item_ings_count = read_varint(bytes, &mut at)?;
    if item_ings_count > MAX_RECIPE_LIST {
        return None;
    }
    let mut ingredients = Vec::with_capacity(item_ings_count as usize);
    for _ in 0..item_ings_count {
        let stacks = read_varint(bytes, &mut at)?;
        if stacks > MAX_RECIPE_LIST {
            return None;
        }
        let mut choices = Vec::with_capacity(stacks as usize);
        for _ in 0..stacks {
            let count = read_varint(bytes, &mut at)?;
            if count == 0 {
                continue;
            }
            let item_id = read_varint(bytes, &mut at)?;
            let added = read_varint(bytes, &mut at)?;
            let removed = read_varint(bytes, &mut at)?;
            if added != 0 || removed != 0 {
                return None;
            }
            choices.push(item_by_id(item_id)?);
        }
        ingredients.push(choices.into_boxed_slice());
    }
    let fluid_ings_count = read_varint(bytes, &mut at)?;
    if fluid_ings_count > MAX_RECIPE_LIST {
        return None;
    }
    let mut fluid_ingredients = Vec::with_capacity(fluid_ings_count as usize);
    for _ in 0..fluid_ings_count {
        let fluids = read_fluid_ingredient(bytes, &mut at, fluid_names)?;
        let amount = i32::try_from(read_varint(bytes, &mut at)?).ok()?;
        fluid_ingredients.push(FluidIngredient {
            fluids: fluids.into_boxed_slice(),
            amount,
        });
    }
    let item_outs_count = read_varint(bytes, &mut at)?;
    if item_outs_count > MAX_RECIPE_LIST {
        return None;
    }
    let mut results = Vec::with_capacity(item_outs_count as usize);
    for _ in 0..item_outs_count {
        let item_id = read_varint(bytes, &mut at)?;
        let added = read_varint(bytes, &mut at)?;
        let removed = read_varint(bytes, &mut at)?;
        if added != 0 || removed != 0 {
            return None;
        }
        let _pad0 = *bytes.get(at)?;
        at += 1;
        let count = u8::try_from(read_varint(bytes, &mut at)?).ok()?;
        let _pad1 = *bytes.get(at)?;
        at += 1;
        let _pad2 = *bytes.get(at)?;
        at += 1;
        let chance_bytes: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        at += 4;
        let chance = f32::from_be_bytes(chance_bytes);
        results.push((ItemStack::new(count, item_by_id(item_id)?), chance));
    }
    let fluid_results = read_fluid_results(bytes, &mut at, fluid_names)?;
    let time = read_varint(bytes, &mut at)?;
    let heat = heat_condition(u8::try_from(read_varint(bytes, &mut at)?).unwrap_or(0));
    let has_fluids = !fluid_ingredients.is_empty() || !fluid_results.is_empty();
    Some(ProcessingRecipe {
        id: leaked(id),
        kind: leaked(kind),
        ingredients: ingredients.into_boxed_slice(),
        fluid_ingredients: fluid_ingredients.into_boxed_slice(),
        results: results.into_boxed_slice(),
        fluid_results: fluid_results.into_boxed_slice(),
        time,
        heat,
        has_fluids,
        keep_held_item: false,
    })
}

/// Decodes Create's `create:mechanical_crafting` recipes from the dump's raw
/// network bytes (`ShapedRecipe.Serializer.STREAM_CODEC` + `accept_mirrored`).
fn mechanical_crafting(dump: &Dump, items: &Items) -> Vec<MechanicalCraftingRecipe> {
    let item_by_id = |id: u32| -> Option<&'static Item> {
        let id = u16::try_from(id).ok()?;
        if id < Item::COUNT {
            Item::from_id(id)
        } else {
            items
                .by_id
                .get(usize::from(id - Item::COUNT))
                .copied()
                .flatten()
        }
    };
    let mut recipes = Vec::new();
    for entry in &dump.recipes {
        if entry.serializer != "create:mechanical_crafting" {
            continue;
        }
        let Some(raw) = entry.bytes.as_deref().and_then(|b64| {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.as_bytes()).ok()
        }) else {
            continue;
        };
        if let Some(decoded) = decode_mechanical_crafting(&entry.id, &raw, &item_by_id) {
            recipes.push(decoded);
        }
    }
    recipes
}

fn decode_mechanical_crafting(
    id: &str,
    bytes: &[u8],
    item_by_id: &impl Fn(u32) -> Option<&'static Item>,
) -> Option<MechanicalCraftingRecipe> {
    let mut at = 0;
    // group string + category varint
    let group_len = usize::try_from(read_varint(bytes, &mut at)?).ok()?;
    at = at.checked_add(group_len)?;
    if at > bytes.len() {
        return None;
    }
    let _category = read_varint(bytes, &mut at)?;
    let width = usize::try_from(read_varint(bytes, &mut at)?).ok()?;
    let height = usize::try_from(read_varint(bytes, &mut at)?).ok()?;
    let slots = width.checked_mul(height)?;
    if slots == 0 || slots > 81 {
        return None;
    }
    let mut ingredients = Vec::with_capacity(slots);
    for _ in 0..slots {
        let count = usize::try_from(read_varint(bytes, &mut at)?).ok()?;
        let mut choices = Vec::with_capacity(count);
        for _ in 0..count {
            let stack_count = read_varint(bytes, &mut at)?;
            if stack_count == 0 {
                continue;
            }
            let item_id = read_varint(bytes, &mut at)?;
            let added = read_varint(bytes, &mut at)?;
            let removed = read_varint(bytes, &mut at)?;
            if added != 0 || removed != 0 {
                return None;
            }
            choices.push(item_by_id(item_id)?);
        }
        ingredients.push(choices.into_boxed_slice());
    }
    let res_count = u8::try_from(read_varint(bytes, &mut at)?).ok()?;
    let res_item = item_by_id(read_varint(bytes, &mut at)?)?;
    let added = read_varint(bytes, &mut at)?;
    let removed = read_varint(bytes, &mut at)?;
    if added != 0 || removed != 0 {
        return None;
    }
    let _show_notification = *bytes.get(at)?;
    at += 1;
    let accept_mirrored = *bytes.get(at)? != 0;
    at += 1;
    if at != bytes.len() {
        return None;
    }
    Some(MechanicalCraftingRecipe {
        id: leaked(id),
        width,
        height,
        ingredients: ingredients.into_boxed_slice(),
        result: ItemStack::new(res_count, res_item),
        accept_mirrored,
    })
}

fn read_varint(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let mut value = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift >= 35 {
            return None;
        }
    }
}

/// `minecraft:recipe_serializer` ids from the dump, so `CUpdateRecipes` can
/// sync Create's processing recipes using the client's exact serializer ids.
fn recipe_serializers(dump: &Dump) -> HashMap<&'static str, i32> {
    dump.registries
        .get("minecraft:recipe_serializer")
        .map(|registry| {
            registry
                .entries
                .iter()
                .filter_map(|(id, name)| i32::try_from(*id).ok().map(|id| (leaked(name), id)))
                .collect()
        })
        .unwrap_or_default()
}

/// The data component types the mods add, from `minecraft:data_component_type`
/// in the dump, each by the id the client's registry gives it.
fn data_component_types(dump: &Dump) -> DataComponentTypes {
    let mut types = DataComponentTypes::default();
    let Some(entries) = dump
        .registries
        .get("minecraft:data_component_type")
        .map(|registry| &registry.entries)
    else {
        return types;
    };
    for (id, name) in entries {
        if name.starts_with("minecraft:") {
            continue;
        }
        let Ok(id) = u16::try_from(*id) else {
            continue;
        };
        let name = leaked(name);
        if types.by_id.len() <= usize::from(id) {
            types.by_id.resize(usize::from(id) + 1, None);
        }
        types.by_id[usize::from(id)] = Some(name);
        types.by_name.insert(name, id);
    }
    types
}

/// Menu type ids from `minecraft:menu` in the dump (`create:package_port`, etc.).
fn menu_types(dump: &Dump) -> HashMap<&'static str, u16> {
    let mut types = HashMap::new();
    let Some(entries) = dump
        .registries
        .get("minecraft:menu")
        .map(|registry| &registry.entries)
    else {
        return types;
    };
    for (id, name) in entries {
        if name.starts_with("minecraft:") {
            continue;
        }
        if let Ok(id) = u16::try_from(*id) {
            types.insert(leaked(name), id);
        }
    }
    types
}

/// Serializer ids from `neoforge:entity_data_serializers` (`create:carriage_data`, etc.).
fn entity_data_serializers(dump: &Dump) -> HashMap<&'static str, u16> {
    let mut types = HashMap::new();
    let Some(entries) = dump
        .registries
        .get("neoforge:entity_data_serializers")
        .map(|registry| &registry.entries)
    else {
        return types;
    };
    for (id, name) in entries {
        if let Ok(id) = u16::try_from(*id) {
            types.insert(leaked(name), id);
        }
    }
    types
}

fn entities(dump: &Dump) -> Result<Entities, String> {
    let vanilla = EntityType::ALL.len();
    let mut by_id: Vec<Option<&'static EntityType>> = Vec::new();
    let mut by_name = HashMap::new();
    for (id, name) in entries(dump, "minecraft:entity_type")? {
        let Some(id) = fitted(*id).filter(|id| usize::from(*id) >= vanilla) else {
            continue;
        };
        let dumped = dump.entities.get(name).cloned().unwrap_or_default();
        let entity: &'static EntityType = &*Box::leak(Box::new(EntityType {
            id,
            attributes: &[],
            experience_reward: 0,
            hurt_sound: None,
            death_sound: None,
            attackable: None,
            // What the mod's mobs are and drop is the mod's to say; none
            // of them spawn from Pumpkin.
            mob: false,
            saveable: true,
            limit_per_chunk: 0,
            summonable: dumped.summon,
            fire_immune: dumped.fire_immune,
            category: match dumped.category.as_deref() {
                Some("monster") => &MobCategory::MONSTER,
                Some("creature") => &MobCategory::CREATURE,
                Some("ambient") => &MobCategory::AMBIENT,
                Some("axolotls") => &MobCategory::AXOLOTLS,
                Some("underground_water_creature") => &MobCategory::UNDERGROUND_WATER_CREATURE,
                Some("water_creature") => &MobCategory::WATER_CREATURE,
                Some("water_ambient") => &MobCategory::WATER_AMBIENT,
                _ => &MobCategory::MISC,
            },
            can_spawn_far_from_player: false,
            client_tracking_range: dumped.tracking,
            update_interval: dumped.interval,
            track_deltas: true,
            dimension: [dumped.width, dumped.height],
            eye_height: dumped.eye,
            spawn_dimensions_scale: 1.0,
            spawn_restriction: SpawnRestriction {
                location: SpawnLocation::Unrestricted,
                heightmap: HeightMap::MotionBlockingNoLeaves,
            },
            resource_name: leaked(name),
        }));
        while by_id.len() < usize::from(id) - vanilla + 1 {
            by_id.push(None);
        }
        by_id[usize::from(id) - vanilla] = Some(entity);
        by_name.insert(entity.resource_name, entity);
    }
    Ok(Entities { by_id, by_name })
}

/// The collision boxes of the mods' states: vanilla boxes keep their ids,
/// new ones follow past them.
#[derive(Default)]
struct Shapes {
    known: Option<HashMap<[u64; 6], u16>>,
    owned: Vec<BoundingBox>,
}

impl Shapes {
    fn ids(&mut self, boxes: &[[f64; 6]]) -> &'static [u16] {
        let known = self.known.get_or_insert_with(|| {
            COLLISION_SHAPES
                .iter()
                .enumerate()
                .map(|(id, shape)| (key(*shape), id as u16))
                .collect()
        });
        let ids = boxes
            .iter()
            .map(|boxed| {
                let shape = BoundingBox::new(
                    Vector3::new(boxed[0], boxed[1], boxed[2]),
                    Vector3::new(boxed[3], boxed[4], boxed[5]),
                );
                if let Some(id) = known.get(&key(shape)) {
                    return *id;
                }
                let id = (COLLISION_SHAPES.len() + self.owned.len()) as u16;
                self.owned.push(shape);
                known.insert(key(shape), id);
                id
            })
            .collect::<Vec<_>>();
        Box::leak(ids.into_boxed_slice())
    }
}

/// A box as bits, so equal boxes hash equal whatever their origin.
const fn key(shape: BoundingBox) -> [u64; 6] {
    [
        shape.min.x.to_bits(),
        shape.min.y.to_bits(),
        shape.min.z.to_bits(),
        shape.max.x.to_bits(),
        shape.max.y.to_bits(),
        shape.max.z.to_bits(),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pumpkin_data::tag::Taggable;
    use std::sync::OnceLock;

    /// The states of a block, each by its properties.
    type AeroStates = &'static [&'static [(&'static str, &'static str)]];

    /// What the aerodynamics need from the mods, after `test:slab`: blocks
    /// by the names the mods give them, each state by its properties.
    const AERO_BLOCKS: &[(&str, AeroStates)] = &[
        ("aeronautics:white_envelope", &[&[]]),
        ("aeronautics:adjustable_burner", &[&[]]),
        ("aeronautics:steam_vent", &[&[]]),
        ("aeronautics:levitite", &[&[]]),
        (
            "simulated:white_symmetric_sail",
            &[&[("axis", "x")], &[("axis", "y")], &[("axis", "z")]],
        ),
        (
            "create:white_sail",
            &[
                &[("facing", "north")],
                &[("facing", "south")],
                &[("facing", "west")],
                &[("facing", "east")],
                &[("facing", "up")],
                &[("facing", "down")],
            ],
        ),
        (
            "simulated:iron_handle",
            &[
                &[("facing", "north"), ("axis_along_first", "false")],
                &[("facing", "west"), ("axis_along_first", "true")],
                &[("facing", "down"), ("axis_along_first", "false")],
            ],
        ),
        (
            "simulated:spring",
            &[
                &[("facing", "north"), ("size", "medium")],
                &[("facing", "east"), ("size", "large")],
                &[("facing", "up"), ("size", "small")],
            ],
        ),
        (
            "simulated:velocity_sensor",
            &[
                &[
                    ("facing", "north"),
                    ("axis_along_first", "false"),
                    ("powered", "0"),
                ],
                &[
                    ("facing", "east"),
                    ("axis_along_first", "false"),
                    ("powered", "0"),
                ],
                &[
                    ("facing", "east"),
                    ("axis_along_first", "true"),
                    ("powered", "0"),
                ],
                &[
                    ("facing", "down"),
                    ("axis_along_first", "false"),
                    ("powered", "0"),
                ],
                &[
                    ("facing", "north"),
                    ("axis_along_first", "true"),
                    ("powered", "0"),
                ],
            ],
        ),
        (
            "simulated:gimbal_sensor",
            &[&[("axis", "x")], &[("axis", "z")]],
        ),
        (
            "simulated:redstone_magnet",
            &[
                &[("facing", "east"), ("powered", "true")],
                &[("facing", "west"), ("powered", "false")],
                &[("facing", "up"), ("powered", "true")],
            ],
        ),
        // Create's contraption blocks, after the ones the tags count.
        (
            "create:mechanical_saw",
            &[
                &[
                    ("facing", "up"),
                    ("axis_along_first", "true"),
                    ("flipped", "false"),
                ],
                &[
                    ("facing", "up"),
                    ("axis_along_first", "false"),
                    ("flipped", "true"),
                ],
                &[
                    ("facing", "up"),
                    ("axis_along_first", "true"),
                    ("flipped", "true"),
                ],
                &[
                    ("facing", "up"),
                    ("axis_along_first", "false"),
                    ("flipped", "false"),
                ],
                &[
                    ("facing", "north"),
                    ("axis_along_first", "true"),
                    ("flipped", "false"),
                ],
                &[
                    ("facing", "west"),
                    ("axis_along_first", "false"),
                    ("flipped", "false"),
                ],
            ],
        ),
        (
            "create:linear_chassis",
            &[
                &[
                    ("axis", "y"),
                    ("sticky_top", "true"),
                    ("sticky_bottom", "false"),
                ],
                &[
                    ("axis", "x"),
                    ("sticky_top", "false"),
                    ("sticky_bottom", "true"),
                ],
                &[
                    ("axis", "y"),
                    ("sticky_top", "false"),
                    ("sticky_bottom", "false"),
                ],
                &[
                    ("axis", "x"),
                    ("sticky_top", "true"),
                    ("sticky_bottom", "false"),
                ],
            ],
        ),
        (
            "create:radial_chassis",
            &[
                &[
                    ("axis", "y"),
                    ("sticky_north", "false"),
                    ("sticky_south", "false"),
                    ("sticky_east", "true"),
                    ("sticky_west", "false"),
                ],
                &[
                    ("axis", "y"),
                    ("sticky_north", "true"),
                    ("sticky_south", "false"),
                    ("sticky_east", "false"),
                    ("sticky_west", "false"),
                ],
                &[
                    ("axis", "y"),
                    ("sticky_north", "false"),
                    ("sticky_south", "true"),
                    ("sticky_east", "false"),
                    ("sticky_west", "false"),
                ],
                &[
                    ("axis", "x"),
                    ("sticky_north", "false"),
                    ("sticky_south", "false"),
                    ("sticky_east", "false"),
                    ("sticky_west", "false"),
                ],
            ],
        ),
        (
            "create:andesite_encased_cogwheel",
            &[
                &[
                    ("axis", "y"),
                    ("top_shaft", "true"),
                    ("bottom_shaft", "false"),
                ],
                &[
                    ("axis", "z"),
                    ("top_shaft", "false"),
                    ("bottom_shaft", "true"),
                ],
                &[
                    ("axis", "z"),
                    ("top_shaft", "true"),
                    ("bottom_shaft", "false"),
                ],
            ],
        ),
        (
            "simulated:rope_connector",
            &[
                &[("facing", "up"), ("axis_along_first", "true")],
                &[("facing", "down"), ("axis_along_first", "true")],
                &[("facing", "north"), ("axis_along_first", "true")],
                &[("facing", "south"), ("axis_along_first", "true")],
                &[("facing", "west"), ("axis_along_first", "true")],
                &[("facing", "east"), ("axis_along_first", "true")],
            ],
        ),
    ];

    /// A dump of one modded block, item and entity type over a stub of
    /// vanilla, with `state_offset` applied to the block's first state id,
    /// and with `aero` the blocks of [`AERO_BLOCKS`] after them.
    fn dump(state_offset: u16, vanilla_first_block: &str, aero: bool) -> serde_json::Value {
        let block = BlockId::COUNT;
        let state = BlockStateId::COUNT + u32::from(state_offset);
        let item = Item::COUNT;
        let entity = EntityType::ALL.len() as u16;
        let mut block_entries = vec![
            serde_json::json!([0, vanilla_first_block]),
            serde_json::json!([block, "test:slab"]),
        ];
        let mut blocks = serde_json::Map::new();
        blocks.insert(
            "minecraft:air".to_owned(),
            serde_json::json!({ "base": 0, "default": 0, "resistance": 0.0, "states": [ { "air": true } ] }),
        );
        blocks.insert(
            "test:slab".to_owned(),
            serde_json::json!({
                "base": state,
                "default": state,
                "blockEntity": "test:holder",
                "resistance": 3.5,
                "states": [
                    { "shape": [[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]], "solid": true, "solidRender": true,
                      "fullCube": true, "canOcclude": true, "sturdy": [true, true, true, true, true, true],
                      "light": 3, "opacity": 15, "push": "normal", "hardness": 1.5, "mapColor": 8,
                      "friction": 0.6, "burn": 20, "ignite": 5, "props": { "facing": "north", "half": "top" } },
                    { "shape": [[0.0, 0.0, 0.0, 1.0, 0.5, 1.0]], "outline": [[0.1, 0.2, 0.3, 0.9, 0.7, 0.9]],
                      "solid": true, "fullCube": false, "sturdy": [true, false, true, true, true, true],
                      "opacity": 0, "push": "destroy", "hardness": 0.5, "toolRequired": true, "props": { "facing": "south", "half": "top" } }
                ]
            }),
        );
        // Vanilla ids in a vanilla tag are the server's own; only the mod's
        // block in `mineable/pickaxe` is news.
        let mut block_tags = vec![
            serde_json::json!(["test:sticky", [block]]),
            serde_json::json!(["minecraft:mineable/pickaxe", [0, block]]),
        ];
        if aero {
            let mut base = state + 2;
            for (index, (name, states)) in AERO_BLOCKS.iter().enumerate() {
                let id = block + 1 + index as u16;
                block_entries.push(serde_json::json!([id, name]));
                let states: Vec<_> = states
                    .iter()
                    .map(|props| {
                        serde_json::json!({
                            "shape": [[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]], "solid": true, "fullCube": true,
                            "hardness": 1.0, "push": "normal", "props": props.iter().map(|(key, value)| ((*key).to_owned(), serde_json::json!(value))).collect::<serde_json::Map<String, serde_json::Value>>()
                        })
                    })
                    .collect();
                blocks.insert(
                    (*name).to_owned(),
                    serde_json::json!({ "base": base, "default": base, "resistance": 1.0, "states": states }),
                );
                base += states.len() as u32;
            }
            for (tag, of) in [
                ("aeronautics:envelope", 0),
                ("aeronautics:airtight", 0),
                ("sable:super_light", 0),
                ("sable:bouncy", 0),
                ("aeronautics:levitite", 3),
                ("simulated:symmetric_sails", 4),
                ("create:windmill_sails", 5),
                ("simulated:handles", 6),
            ] {
                block_tags.push(serde_json::json!([tag, [block + 1 + of]]));
            }
        }
        serde_json::json!({
            "format": 3,
            "game": { "version": "test" },
            "registries": {
                "minecraft:block": { "sync": true, "entries": block_entries },
                "minecraft:item": { "sync": true, "entries": [[0, "minecraft:air"], [item, "test:slab"], [item + 1, "test:dust"], [item + 2, "create:cardboard_package_12x12"]] },
                "minecraft:entity_type": { "sync": true, "entries": [[0, "minecraft:allay"], [entity, "test:glue"]] },
                "minecraft:block_entity_type": { "sync": true, "entries": [[BLOCK_ENTITY_TYPES.len() as u16 + 3, "test:holder"]] },
                "minecraft:data_component_type": { "sync": true, "entries": [[0, "minecraft:custom_data"], [57, "test:first_shaft"], [59, "test:second"], [60, "create:package_address"], [61, "create:package_contents"], [62, "create:package_order_data"], [63, "create:package_order_context"]] },
            },
            "blocks": blocks,
            "items": { "test:slab": { "maxStack": 16, "maxDamage": 250 }, "test:dust": { "maxStack": 64 }, "create:cardboard_package_12x12": { "maxStack": 1 } },
            "processing": test_processing_recipes(),
            "recipes": [
                { "id": "create:mixing/heated", "serializer": "create:mixing", "bytes": "ZAE=" }
            ],
            "entities": { "test:glue": { "width": 0.5, "height": 0.5, "eye": 0.25, "tracking": 10, "interval": 2147483647u32, "summon": true } },
            "tags": {
                "block": block_tags,
                "entity_type": [["test:keeps", [entity]]],
                "item": [["test:brush", [0, item]]]
            },
            "serverConfigs": ["test-server.toml", "sable-server.toml"]
        })
    }

    /// The dump with the mods' blocks, written once.
    fn test_processing_recipes() -> serde_json::Value {
        serde_json::json!([
            { "type": "create:crushing", "id": "create:crushing/gravel", "ingredients": [["minecraft:gravel"]],
              "results": [{ "item": "minecraft:sand", "count": 1, "chance": 1.0 }, { "item": "minecraft:flint", "count": 1, "chance": 0.25 }], "time": 150 },
            { "type": "create:crushing", "id": "create:crushing/cobblestone", "ingredients": [["minecraft:cobblestone", "test:slab"]],
              "results": [{ "item": "minecraft:gravel", "count": 1, "chance": 1.0 }], "time": 100 },
            { "type": "create:cutting", "id": "create:cutting/oak_log", "ingredients": [["minecraft:oak_log"]],
              "results": [{ "item": "minecraft:stripped_oak_log", "count": 1, "chance": 1.0 }], "time": 50 },
            { "type": "create:mixing", "id": "create:mixing/heated", "ingredients": [["minecraft:gravel"]],
              "results": [{ "item": "minecraft:sand", "count": 1, "chance": 1.0 }], "time": 100 },
            { "type": "create:mixing", "id": "create:mixing/seething", "ingredients": [["minecraft:gravel"]],
              "results": [{ "item": "minecraft:flint", "count": 1, "chance": 1.0 }], "time": 100, "heat": 2 }
        ])
    }

    fn test_profile_path() -> &'static std::path::Path {
        static PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
        PATH.get_or_init(|| write(&dump(0, "minecraft:air", true), "pumpkin-profile-test.json"))
    }

    /// Installs the test dump into the global tables, once per test
    /// process. A test that looks the mods' blocks up calls this first.
    pub fn install_test_profile() {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            if let Ok(profile) = load(test_profile_path()) {
                let _ = pumpkin_data::mods::install(profile.modded);
            }
        });
    }

    fn write(dump: &serde_json::Value, name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, dump.to_string()).ok();
        path
    }

    /// Every lookup a server makes into the installed tables ends at the
    /// dump's entries.
    fn processing_recipes_resolve() {
        let crushing =
            pumpkin_data::mods::processing_recipes("create:crushing", &Item::COBBLESTONE)
                .collect::<Vec<_>>();
        assert_eq!(crushing.len(), 1);
        assert_eq!(crushing[0].time, 100);
        let (result, chance) = &crushing[0].results[0];
        assert_eq!(
            (result.item.registry_key, result.item_count, *chance),
            ("gravel", 1, 1.0)
        );
        assert!(pumpkin_data::mods::processing_recipe("create:cutting", &Item::OAK_LOG).is_some());
        assert!(pumpkin_data::mods::processing_recipe("create:crushing", &Item::DIRT).is_none());
        let heats = pumpkin_data::mods::processing_recipes("create:mixing", &Item::GRAVEL)
            .map(|recipe| (recipe.id, recipe.heat))
            .collect::<Vec<_>>();
        assert_eq!(
            heats,
            [
                ("create:mixing/heated", HeatCondition::Heated),
                ("create:mixing/seething", HeatCondition::Superheated)
            ]
        );
        assert_eq!(crushing[0].heat, HeatCondition::None);
    }

    fn data_component_types_resolve() {
        assert_eq!(
            (
                pumpkin_data::mods::data_component_type(57),
                pumpkin_data::mods::data_component_type(58),
                pumpkin_data::mods::data_component_type_id("test:second"),
                pumpkin_data::mods::data_component_type_id("minecraft:custom_data"),
            ),
            (Some("test:first_shaft"), None, Some(59), None)
        );
    }

    fn every_way_in_resolves(
        slab: &'static Block,
        first: &'static BlockState,
        half: &'static BlockState,
        item: &'static Item,
        glue: &'static EntityType,
        entity_type: u16,
    ) {
        let entity = EntityType::ALL.len() as u16;
        assert_eq!(
            BlockStateId::new_or_air(first.id.as_u32() + 1)
                .to_block()
                .name,
            "test:slab"
        );
        assert_eq!(Block::from_registry_key("test:slab"), Some(slab));
        assert_eq!(Block::from_item_id(Item::COUNT), Some(slab));
        assert_eq!(Item::from_id(Item::COUNT), Some(item));
        // Modded items say how high they stack, 64 included: a stack without
        // the component does not stack at all.
        let dust = Item::from_registry_key("test:dust").map(|dust| ItemStack::new(2, dust));
        assert_eq!(dust.map(|dust| dust.get_max_stack_size()), Some(64));
        assert_eq!(ItemStack::new(2, item).get_max_stack_size(), 16);
        assert_eq!(
            pumpkin_data::mods::block_entity_type(entity_type),
            Some("test:holder")
        );
        assert_eq!(
            pumpkin_data::mods::block_entity_type_id("test:holder"),
            Some(entity_type)
        );
        assert_eq!(EntityType::from_raw(entity), Some(glue));
        assert_eq!(EntityType::from_name("test:glue"), Some(glue));
        // The shape ids past the vanilla boxes reach the new boxes.
        let boxed: Vec<_> = half.get_block_outline_shapes().collect();
        assert_eq!(boxed.len(), 1);
        assert_eq!((boxed[0].min.x, boxed[0].max.y), (0.1, 0.7));
        let collision: Vec<_> = half.get_block_collision_shapes().collect();
        assert_eq!(collision[0].max.y, 0.5);
    }

    /// The states' properties and the mod's tags are read back; vanilla's
    /// own tags are the server's already.
    fn properties_and_tags_resolve(
        slab: &'static Block,
        first: &'static BlockState,
        half: &'static BlockState,
        glue: &'static EntityType,
    ) {
        assert_eq!(
            pumpkin_data::mods::state_props(first.id),
            [("facing", "north"), ("half", "top")]
        );
        assert_eq!(
            pumpkin_data::mods::state_with(slab, &[("facing", "south"), ("half", "top")])
                .map(|s| s.id),
            Some(half.id)
        );
        assert!(pumpkin_data::mods::block_has_tag(slab, "test:sticky"));
        // The mod's block sits in a vanilla tag; vanilla's own entries of it
        // are not repeated, nor is the block in another vanilla tag.
        assert!(pumpkin_data::mods::block_has_tag(
            slab,
            "minecraft:mineable/pickaxe"
        ));
        assert!(!pumpkin_data::mods::block_has_tag(
            &Block::STONE,
            "minecraft:mineable/pickaxe"
        ));
        assert!(!pumpkin_data::mods::block_has_tag(slab, "minecraft:doors"));
        // The tool rules ask a block by tag, in any spelling.
        assert_eq!(
            slab.is_tagged_with("minecraft:mineable/pickaxe"),
            Some(true)
        );
        assert_eq!(
            slab.is_tagged_with("#minecraft:mineable/pickaxe"),
            Some(true)
        );
        assert_eq!(slab.is_tagged_with("mineable/pickaxe"), Some(true));
        assert_eq!(slab.is_tagged_with("test:sticky"), Some(true));
        assert_eq!(Block::STONE.is_tagged_with("mineable/pickaxe"), Some(true));
        assert_eq!(slab.is_tagged_with("test:none"), Some(false));
        assert!(pumpkin_data::mods::entity_has_tag(glue, "test:keeps"));
        // A turn moves a mod's block by its properties, as vanilla's does;
        // with no state for the turned properties, it stays as it is.
        assert_eq!(
            first
                .rotate(pumpkin_data::block_rotation::Rotation::Rotate180)
                .id,
            half.id
        );
        assert_eq!(
            first
                .rotate(pumpkin_data::block_rotation::Rotation::Clockwise90)
                .id,
            first.id
        );
    }

    #[test]
    fn a_dump_becomes_the_modded_registries() -> Result<(), &'static str> {
        install_test_profile();
        let profile = load(test_profile_path())
            .map_err(|error| -> &'static str { Box::leak(error.into_boxed_str()) })?;
        let Profile {
            modded,
            namespaces,
            server_configs,
            recipes: _,
            unfitted: _,
        } = profile;
        assert_eq!(
            namespaces.iter().map(String::as_str).collect::<Vec<_>>(),
            ["test", "aeronautics", "simulated", "create"]
        );
        assert_eq!(
            server_configs
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["test-server.toml", "sable-server.toml"]
        );
        assert_eq!(modded.block_entity_types.by_id, ["", "", "", "test:holder"]);
        // A mod's data component types resolve by the client's id and by name; vanilla's stay out.
        assert_eq!(modded.data_component_types.by_id.len(), 64);
        data_component_types_resolve();
        // The recipes keep the dump's order and take modded items as well as vanilla's.
        processing_recipes_resolve();
        // The collision boxes are vanilla's; the odd outline is a new one.
        assert_eq!(modded.blocks.shapes.len(), 1);
        let entity_type = BLOCK_ENTITY_TYPES.len() as u16 + 3;
        let [first, half] = [
            modded.blocks.states[0],
            modded.blocks.states[BlockStateId::COUNT as usize + 1 - BlockStateId::COUNT as usize],
        ];
        assert!(first.is_solid_render() && first.is_full_cube() && first.can_occlude());
        assert!(first.is_side_solid(pumpkin_data::BlockDirection::Up));
        assert_eq!(
            (first.luminance, first.opacity, first.block_entity_type),
            (3, 15, entity_type)
        );
        assert!(!half.is_full_cube() && half.is_solid());
        assert!(!half.is_side_solid(pumpkin_data::BlockDirection::Up));
        assert!(half.is_side_solid(pumpkin_data::BlockDirection::Down));
        assert!(half.tool_required() && !half.replaceable());
        assert_eq!(half.outline_shapes, [COLLISION_SHAPES.len() as u16]);
        let slab = modded.blocks.by_name["test:slab"];
        assert_eq!(
            (slab.hardness, slab.blast_resistance, slab.slipperiness),
            (1.5, 3.5, 0.6)
        );
        assert_eq!(slab.item_id, Item::COUNT);
        assert_eq!(slab.default_state.id, first.id);
        assert_eq!(slab.states.len(), 2);
        let flammable = slab.flammable.as_ref().ok_or("flammable")?;
        assert_eq!((flammable.spread_chance, flammable.burn_chance), (5, 20));
        // The mods' tags, without vanilla's own.
        let mut tags: Vec<&str> = modded.block_tags.keys().copied().collect();
        tags.sort_unstable();
        assert_eq!(
            tags,
            [
                "aeronautics:airtight",
                "aeronautics:envelope",
                "aeronautics:levitite",
                "create:windmill_sails",
                "minecraft:mineable/pickaxe",
                "sable:bouncy",
                "sable:super_light",
                "simulated:handles",
                "simulated:symmetric_sails",
                "test:sticky"
            ]
        );
        let item = modded.items.by_id[0].ok_or("item")?;
        assert_eq!(item.registry_key, "test:slab");
        assert_eq!(item.components.len(), 2);
        assert!(pumpkin_data::mods::item_has_tag(item, "test:brush"));
        assert!(!pumpkin_data::mods::item_has_tag(item, "test:none"));
        let glue = modded.entities.by_id[0].ok_or("entity")?;
        assert_eq!(
            (glue.width(), glue.height(), glue.eye_height),
            (0.5, 0.5, 0.25)
        );
        assert!(glue.summonable && glue.client_tracking_range == 10);

        drop(modded);
        every_way_in_resolves(slab, first, half, item, glue, entity_type);
        properties_and_tags_resolve(slab, first, half, glue);
        Ok(())
    }

    #[test]
    fn a_dump_of_another_game_version_is_refused() {
        let path = write(
            &dump(0, "minecraft:stone", false),
            "pumpkin-profile-wrong.json",
        );
        let error = load(&path).err().unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        assert!(error.contains("another version"), "{error}");
    }

    #[test]
    fn states_that_leave_a_gap_are_refused() {
        let path = write(&dump(1, "minecraft:air", false), "pumpkin-profile-gap.json");
        let error = load(&path).err().unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        assert!(error.contains("was expected"), "{error}");
    }

    #[test]
    fn states_past_u16_max_fit_without_truncation() {
        let block = BlockId::COUNT;
        let first_state = BlockStateId::COUNT;
        let filler_states = (u32::from(u16::MAX) - first_state + 1) as usize;
        let overflow_base = first_state + filler_states as u32;
        assert!(overflow_base > u32::from(u16::MAX));

        let empty_state = serde_json::json!({ "solid": true, "hardness": 1.0 });
        let raw = serde_json::json!({
            "format": 3,
            "game": { "version": "test" },
            "registries": {
                "minecraft:block": {
                    "sync": true,
                    "entries": [
                        [0, "minecraft:air"],
                        [block, "test:filler"],
                        [block + 1, "offroad:wheel_mount"]
                    ]
                },
                "minecraft:item": { "sync": true, "entries": [[0, "minecraft:air"]] },
                "minecraft:entity_type": { "sync": true, "entries": [[0, "minecraft:allay"]] },
                "minecraft:block_entity_type": { "sync": true, "entries": [[0, "minecraft:furnace"]] },
                "minecraft:data_component_type": { "sync": true, "entries": [[0, "minecraft:custom_data"]] }
            },
            "blocks": {
                "minecraft:air": { "base": 0, "default": 0, "resistance": 0.0, "states": [{ "air": true }] },
                "test:filler": {
                    "base": first_state,
                    "default": first_state,
                    "resistance": 1.0,
                    "states": vec![empty_state; filler_states]
                },
                "offroad:wheel_mount": {
                    "base": overflow_base,
                    "default": overflow_base,
                    "resistance": 2.0,
                    "states": [
                        { "solid": true, "hardness": 1.0, "props": { "facing": "north" } },
                        { "solid": true, "hardness": 1.0, "props": { "facing": "south" } }
                    ]
                }
            },
            "items": {},
            "entities": {},
            "tags": {},
            "serverConfigs": []
        });
        let path = write(&raw, "pumpkin-profile-u32-states.json");
        let profile = load(&path).expect("dump exceeding u16::MAX states should load");
        let _ = std::fs::remove_file(&path);
        assert_eq!(profile.unfitted, 0);
        let wheel = profile.modded.blocks.by_name["offroad:wheel_mount"];
        assert_eq!(wheel.default_state.id.as_u32(), overflow_base);
        assert_eq!(wheel.states[1].id.as_u32(), overflow_base + 1);
    }
}
