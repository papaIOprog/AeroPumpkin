//! Modded content. A pack profile, built once at startup from a registry
//! dump of the clients that join, tells the registries what those clients
//! add to vanilla.
//!
//! The switches in the configuration say which of Pumpkin's ports of those
//! mods run; each port lives in its own module here.

pub mod aeronautics;
pub mod create;
pub mod glue;
pub mod offroad;
pub mod packets;
pub mod profile;
pub mod sails;
pub mod simulated;

use std::path::Path;
use std::sync::OnceLock;

use pumpkin_config::ModsConfig;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockId, BlockStateId, item::Item};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use tracing::{error, info, warn};

use crate::entity::EntityBase;

/// An entity's behaviour, shared as the world keeps it.
type EntityBaseRef = std::sync::Arc<dyn EntityBase>;

/// The installed profile, with what was installed with it.
struct Installed {
    /// The mods the profile shows content of, by namespace.
    namespaces: Box<[String]>,
    config: ModsConfig,
    /// The server config files the pack's clients expect, by file name.
    server_configs: Box<[String]>,
    /// The mods' recipes, vanilla's serializers as JSON and the rest as
    /// the bytes their clients take.
    recipes: Box<[profile::ModdedRecipe]>,
}

static INSTALLED: OnceLock<Installed> = OnceLock::new();

/// Installs the pack profile the configuration names, if any. It runs
/// before the first registry is built, so that everything after it sees
/// the mods' content.
pub fn install(config: &ModsConfig) {
    let Some(name) = config.profile.as_deref() else {
        info!("Mods: no profile is configured, so the server knows vanilla content only");
        return;
    };
    let path = Path::new(name);
    let profile = match profile::load(path) {
        Ok(profile) => profile,
        Err(error) => {
            error!(
                "Mods: the profile {} was refused: {error}. The server knows vanilla content only, so modded clients will not find their blocks here",
                path.display()
            );
            return;
        }
    };
    let blocks = profile.modded.blocks.by_id.len();
    let states = profile.modded.blocks.states.len();
    if profile.unfitted > 0 {
        warn!(
            "Mods: {} blocks of the profile have more states than a world can hold ({} in all) and stay unknown to the server",
            profile.unfitted, states
        );
    }
    let items = profile.modded.items.by_id.iter().flatten().count();
    let entities = profile.modded.entities.by_id.iter().flatten().count();
    let switched: Vec<&str> = profile
        .namespaces
        .iter()
        .map(String::as_str)
        .filter(|namespace| config.enabled(namespace))
        .collect();
    if pumpkin_data::mods::install(profile.modded).is_err() {
        warn!(
            "Mods: a profile is installed already; {} was not read",
            path.display()
        );
        return;
    }
    let switched = if switched.is_empty() {
        "none of their ports".to_owned()
    } else {
        switched.join(", ")
    };
    info!(
        "Mods: {blocks} blocks ({states} states), {items} items and {entities} entity types from {}; on: {switched}",
        path.display()
    );
    let _ = INSTALLED.set(Installed {
        namespaces: profile.namespaces,
        config: config.clone(),
        server_configs: profile.server_configs,
        recipes: profile.recipes,
    });
}

/// Adds the mods' recipes to `recipes`, after the data packs'.
///
/// A vanilla serializer's recipe becomes one the server runs; a mod's own
/// becomes the bytes its clients take, which `CUpdateRecipes` passes on. A
/// data pack's recipe of the same id wins.
pub fn add_modded_recipes(recipes: &mut Vec<pumpkin_protocol::codec::recipe::DynamicRecipe>) {
    use pumpkin_protocol::codec::recipe::{DynamicRecipe, OwnedForwardedRecipe};

    let Some(installed) = INSTALLED.get() else {
        return;
    };
    let taken: Vec<String> = recipes
        .iter()
        .filter_map(DynamicRecipe::recipe_id)
        .map(ToOwned::to_owned)
        .collect();
    let mut added = 0;
    let mut forwarded = 0;
    for recipe in &installed.recipes {
        if let profile::ModdedRecipe::Json {
            id,
            serializer,
            json,
        } = recipe
        {
            if taken.iter().any(|taken| taken == id) {
                continue;
            }
            let Some((namespace, path)) = id.split_once(':') else {
                continue;
            };
            let typed = with_type(json, serializer);
            if let Some(parsed) =
                crate::data::datapack::recipe_loader::parse_recipe(namespace, path, &typed)
            {
                recipes.push(parsed);
                added += 1;
            } else {
                warn!("Mods: recipe {id} is of a kind the server cannot run");
            }
        } else if let profile::ModdedRecipe::Forwarded {
            id,
            serializer,
            payload,
        } = recipe
        {
            let Some(serializer_id) = pumpkin_data::mods::recipe_serializer_id(serializer) else {
                warn!(
                    "Mods: recipe {id} is of serializer {serializer}, which the profile does not list"
                );
                continue;
            };
            if taken.iter().any(|taken| taken == id) {
                continue;
            }
            recipes.push(DynamicRecipe::Forwarded(OwnedForwardedRecipe {
                id: id.clone(),
                serializer_id,
                payload: payload.clone(),
            }));
            forwarded += 1;
        }
    }
    if added + forwarded > 0 {
        info!("Mods: {added} recipes to run and {forwarded} to pass on to the clients");
    }
}

/// The dump's JSON of a recipe with the `type` a data pack's file carries:
/// a serializer's codec writes its own fields only, so the type comes from
/// the dump's serializer column. JSON that has one keeps it.
fn with_type(json: &str, serializer: &str) -> String {
    let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(json) else {
        return json.to_owned();
    };
    fields
        .entry("type")
        .or_insert_with(|| serde_json::Value::String(serializer.to_owned()));
    serde_json::Value::Object(fields).to_string()
}

/// Registers the behaviours of the mods' blocks whose ports are
/// switched on; called as the block registry is built.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    create::register_blocks(blocks);
    simulated::register_blocks(blocks);
    aeronautics::register_blocks(blocks);
    offroad::register_blocks(blocks);
    blocks.register(aeronautics::levitite::LevititeBlendBlock);
    blocks.register(sails::SailBlock);
    blocks.register(sails::SailFrameBlock);
    blocks.register(sails::SymmetricSailBlock);
}

/// Registers the behaviours of the mods' items whose ports are switched on;
/// called as the item registry is built.
pub fn register_items(items: &mut crate::item::registry::ItemRegistry) {
    create::register_items(items);
    simulated::register_items(items);
    aeronautics::levitite::register_items(items);
}

/// Whether `stack` holds the item `name` (`namespace:path`) the profile
/// knows.
#[must_use]
pub(crate) fn is_item(stack: &ItemStack, name: &str) -> bool {
    Item::from_registry_key(name).is_some_and(|item| item.id == stack.item.id)
}

/// Alternate item dropped by a modded block that has no item of its own
/// (`Block.item_id == u16::MAX`), matching Create's `dropOther` loot tables.
#[must_use]
pub(crate) fn fallback_drop_item(block_name: &str) -> Option<&'static Item> {
    let item_name = match block_name {
        create::logistics::funnel::ANDESITE_BELT_FUNNEL => {
            create::logistics::funnel::ANDESITE_FUNNEL
        }
        create::logistics::funnel::BRASS_BELT_FUNNEL => create::logistics::funnel::BRASS_FUNNEL,
        create::kinetics::machines::burner::LIT_BLAZE_BURNER => {
            create::kinetics::machines::burner::EMPTY_BLAZE_BURNER
        }
        create::contraption::piston::PISTON_HEAD => create::contraption::piston::EXTENSION_POLE,
        _ => return None,
    };
    Item::from_registry_key(item_name)
}

/// Alternate item dropped by a modded block whose table goes by its state,
/// matching Create's `dropOther` and property-conditioned loot tables.
pub(crate) fn state_drop_item(
    block_name: &str,
    state: Option<BlockStateId>,
) -> Option<&'static Item> {
    if block_name == create::kinetics::machines::burner::BLAZE_BURNER
        && state.is_some_and(|state| {
            create::kinetics::machines::burner::heat_level(state)
                == Some(pumpkin_data::mods::HeatLevel::None)
        })
    {
        return Item::from_registry_key(create::kinetics::machines::burner::EMPTY_BLAZE_BURNER);
    }
    None
}

/// The block entity of a mod's type `kind` whose logic Pumpkin runs, as a
/// new one at `position`; `None` for any other type.
pub(crate) fn create_block_entity(
    kind: &str,
    position: BlockPos,
) -> Option<std::sync::Arc<dyn crate::block::entities::BlockEntity>> {
    create::kinetics::blocks::create_block_entity(kind, position)
        .or_else(|| simulated::create_block_entity(kind, position))
        .or_else(|| aeronautics::create_block_entity(kind, position))
        .or_else(|| offroad::create_block_entity(kind, position))
}

/// The same from the NBT a chunk or a move kept of it.
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<std::sync::Arc<dyn crate::block::entities::BlockEntity>> {
    create::kinetics::blocks::block_entity_from_nbt(kind, nbt, position)
        .or_else(|| simulated::block_entity_from_nbt(kind, nbt, position))
        .or_else(|| aeronautics::block_entity_from_nbt(kind, nbt, position))
        .or_else(|| offroad::block_entity_from_nbt(kind, nbt, position))
}

/// What gives an entity of a mod's type its behaviour (`EntityType.create`),
/// by the type it was saved as; `None` for a vanilla type. What the entity
/// kept is read into it after, by `read_nbt_non_mut`.
pub(crate) fn entity_constructor(
    entity_type: &'static pumpkin_data::entity::EntityType,
) -> Option<fn(crate::entity::Entity) -> EntityBaseRef> {
    match entity_type.resource_name {
        create::contraption::entity::CONTRAPTION_ENTITY
        | create::contraption::entity::GANTRY_CONTRAPTION_ENTITY
        | create::contraption::entity::ORIENTED_CONTRAPTION_ENTITY
        | create::contraption::propeller::PROPELLER_CONTRAPTION_ENTITY
        | offroad::BOREHEAD_CONTRAPTION_ENTITY => Some(|entity| {
            create::contraption::entity::ControlledContraptionEntity::from_entity(entity)
                as EntityBaseRef
        }),
        create::contraption::seat::SEAT => Some(|entity| {
            create::contraption::seat::SeatEntity::from_entity(entity) as EntityBaseRef
        }),
        create::trains::train::CARRIAGE_CONTRAPTION_ENTITY => Some(|entity| {
            create::trains::train::CarriageContraptionEntity::from_entity(entity) as EntityBaseRef
        }),
        "create:super_glue" => Some(|entity| {
            glue::GlueEntity::from_entity(entity, glue::GlueKind::Super) as EntityBaseRef
        }),
        "simulated:honey_glue" => Some(|entity| {
            glue::GlueEntity::from_entity(entity, glue::GlueKind::Honey) as EntityBaseRef
        }),
        aeronautics::gust::GUST => {
            Some(|entity| aeronautics::gust::GustEntity::from_entity(entity) as EntityBaseRef)
        }
        create::potato_cannon::POTATO_PROJECTILE => Some(|entity| {
            create::potato_cannon::PotatoProjectileEntity::from_entity(entity) as EntityBaseRef
        }),
        _ => None,
    }
}

/// Whether the installed profile shows content of the mod `namespace`.
#[must_use]
pub fn present(namespace: &str) -> bool {
    INSTALLED
        .get()
        .is_some_and(|installed| installed.namespaces.iter().any(|known| known == namespace))
}

/// Whether Pumpkin's port of the mod `namespace` runs: the profile shows
/// its content, and the configuration switches it on.
#[must_use]
pub fn active(namespace: &str) -> bool {
    INSTALLED
        .get()
        .is_some_and(|installed| installed.config.enabled(namespace))
        && present(namespace)
}

/// The ids of the blocks `names` (`namespace:path`) for a port of the mod
/// `namespace` to be registered under; none when the port is switched off,
/// so that the blocks stay inert.
#[must_use]
pub fn ported_blocks(namespace: &str, names: &[&str]) -> Box<[BlockId]> {
    if !active(namespace) {
        return Vec::new().into_boxed_slice();
    }
    names
        .iter()
        .filter_map(|name| Block::from_registry_key(name))
        .map(|block| block.id)
        .collect()
}

/// The ids of the items `names` for a port of the mod `namespace`; none
/// when the port is switched off.
#[must_use]
pub fn ported_items(namespace: &str, names: &[&str]) -> Box<[u16]> {
    if !active(namespace) {
        return Vec::new().into_boxed_slice();
    }
    names
        .iter()
        .filter_map(|name| Item::from_registry_key(name))
        .map(|item| item.id)
        .collect()
}

/// The server config files to send a modded client: those of the loader and
/// of Sable,
/// then those of the installed profile's pack. A client only loads a mod's
/// server config once the server sends its file.
#[must_use]
pub fn server_config_files() -> Vec<&'static str> {
    let mut files: Vec<&'static str> = crate::net::java::neoforge::SERVER_CONFIG_FILES.to_vec();
    if let Some(installed) = INSTALLED.get() {
        let known: Box<[&str]> = installed
            .server_configs
            .iter()
            .map(String::as_str)
            .filter(|file| !files.contains(file))
            .collect();
        files.extend(known);
    }
    files
}

#[cfg(test)]
mod tests {
    use pumpkin_protocol::codec::recipe::DynamicRecipe;
    use serde_json::Value;

    use super::with_type;
    use crate::data::datapack::recipe_loader::parse_recipe;

    /// What `ShapedRecipe.Serializer.codec` writes for Create's andesite
    /// alloy: its own fields, no `type`.
    const DUMPED: &str = r#"{"category":"misc","key":{"A":{"item":"minecraft:iron_nugget"}},"pattern":["A A"," A "],"result":{"id":"create:andesite_alloy","count":1}}"#;

    #[test]
    fn a_dumped_recipe_takes_its_type_from_the_serializer_column() {
        assert!(parse_recipe("create", "crafting/andesite_alloy", DUMPED).is_none());
        let typed = with_type(DUMPED, "minecraft:crafting_shaped");
        assert!(matches!(
            parse_recipe("create", "crafting/andesite_alloy", &typed),
            Some(DynamicRecipe::Crafting(_))
        ));
    }

    #[test]
    fn a_type_the_dump_wrote_is_kept() {
        let typed = r#"{"type":"minecraft:crafting_shapeless","category":"misc","ingredients":[{"item":"minecraft:iron_nugget"}],"result":{"id":"create:andesite_alloy","count":1}}"#;
        let again: Value = serde_json::from_str(&with_type(typed, "minecraft:crafting_shaped"))
            .unwrap_or(Value::Null);
        assert_eq!(again, serde_json::from_str(typed).unwrap_or(Value::Null));
    }
}
