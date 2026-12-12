//! Create's cardboard packages (`PackageItem`, `PackageStyles`) and glob
//! address matching, ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.box`.

use std::any::Any;

use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::modded_component::{ModdedComponentCodec, register_modded_component};
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::block::registry::BlockActionResult;
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::glue::play_named_sound;

/// `PackageItem.SLOTS`: a package holds up to 9 item stacks.
pub const PACKAGE_SLOTS: usize = 9;

pub const PACKAGE_ADDRESS: &str = "create:package_address";
pub const PACKAGE_CONTENTS: &str = "create:package_contents";
pub const PACKAGE_ORDER_DATA: &str = "create:package_order_data";
pub const PACKAGE_ORDER_CONTEXT: &str = "create:package_order_context";
const PACKAGE_POP_SOUND: &str = "create:package_pop";

/// `PackageStyles.STANDARD_BOXES`.
pub const STANDARD_BOXES: [&str; 4] = [
    "create:cardboard_package_12x12",
    "create:cardboard_package_10x12",
    "create:cardboard_package_10x8",
    "create:cardboard_package_12x10",
];

/// `PackageStyles.RARE_BOXES`.
pub const RARE_BOXES: [&str; 10] = [
    "create:rare_creeper_package",
    "create:rare_darcy_package",
    "create:rare_evan_package",
    "create:rare_jinx_package",
    "create:rare_kryppers_package",
    "create:rare_simi_package",
    "create:rare_starlotte_package",
    "create:rare_thunder_package",
    "create:rare_up_package",
    "create:rare_vector_package",
];

/// All 14 package items registered by Create.
pub const ALL_BOXES: [&str; 14] = [
    "create:cardboard_package_12x12",
    "create:cardboard_package_10x12",
    "create:cardboard_package_10x8",
    "create:cardboard_package_12x10",
    "create:rare_creeper_package",
    "create:rare_darcy_package",
    "create:rare_evan_package",
    "create:rare_jinx_package",
    "create:rare_kryppers_package",
    "create:rare_simi_package",
    "create:rare_starlotte_package",
    "create:rare_thunder_package",
    "create:rare_up_package",
    "create:rare_vector_package",
];

/// Registers the modded data component codecs carried by Create packages.
pub fn register_components() {
    register_modded_component(PACKAGE_ADDRESS, ModdedComponentCodec::String);
    register_modded_component(
        PACKAGE_CONTENTS,
        ModdedComponentCodec::ItemContainerContents,
    );
    register_modded_component(PACKAGE_ORDER_DATA, ModdedComponentCodec::PackageOrderData);
    register_modded_component(
        PACKAGE_ORDER_CONTEXT,
        ModdedComponentCodec::PackageOrderContext,
    );
}

/// `PackageItem.PackageOrderData`: fragment tracking for multi-packager orders
/// reassembled by a re-packager.
#[derive(Clone, Debug)]
pub struct OrderData {
    pub order_id: i32,
    pub link_index: i32,
    pub is_final_link: bool,
    pub fragment_index: i32,
    pub is_final: bool,
    pub order_context: Option<NbtCompound>,
}

/// `PackageItem.setOrder`.
pub fn set_order(stack: &mut ItemStack, data: &OrderData) {
    let Some(id) = mods::data_component_type_id(PACKAGE_ORDER_DATA) else {
        return;
    };
    let mut tag = NbtCompound::new();
    tag.put_int("order_id", data.order_id);
    tag.put_int("link_index", data.link_index);
    tag.put_bool("is_final_link", data.is_final_link);
    tag.put_int("fragment_index", data.fragment_index);
    tag.put_bool("is_final", data.is_final);
    if let Some(ctx) = &data.order_context {
        tag.put_compound("order_context", ctx.clone());
    }
    stack.set_modded_component(id, NbtTag::Compound(tag));
}

/// `PackageItem.hasOrderData`.
#[must_use]
pub fn has_order_data(stack: &ItemStack) -> bool {
    mods::data_component_type_id(PACKAGE_ORDER_DATA).is_some_and(|id| {
        stack
            .modded
            .iter()
            .any(|c| c.type_id == id && c.value.is_some())
    })
}

/// `BigItemStack`: an item stack with an integer count that may exceed a
/// stack.
#[derive(Clone)]
pub struct BigItemStack {
    pub stack: ItemStack,
    pub count: i32,
}

impl BigItemStack {
    /// `BigItemStack.INF`: what a creative crate holds.
    pub const INF: i32 = 1_000_000_000;

    #[must_use]
    pub const fn new(stack: ItemStack, count: i32) -> Self {
        Self { stack, count }
    }
}

/// `PackageOrder.CODEC`: `{ entries: [{ item_stack, count }] }`.
#[must_use]
pub fn write_package_order(stacks: &[BigItemStack]) -> NbtCompound {
    let mut order = NbtCompound::new();
    let entries: Vec<NbtTag> = stacks
        .iter()
        .map(|entry| {
            let mut tag = NbtCompound::new();
            let mut item = NbtCompound::new();
            if !entry.stack.is_empty() {
                entry.stack.write_item_stack(&mut item);
            }
            tag.put_compound("item_stack", item);
            tag.put_int("count", entry.count);
            NbtTag::Compound(tag)
        })
        .collect();
    order.put_list("entries", entries);
    order
}

/// Reads `PackageOrder.CODEC` (`{ entries: [...] }`) into big stacks.
#[must_use]
pub fn read_package_order_entries(order: &NbtCompound) -> Vec<BigItemStack> {
    order
        .get_list("entries")
        .unwrap_or(&[])
        .iter()
        .filter_map(|entry| {
            let entry = entry.extract_compound()?;
            Some(BigItemStack::new(
                entry
                    .get_compound("item_stack")
                    .and_then(ItemStack::read_item_stack)
                    .unwrap_or_else(|| ItemStack::EMPTY.clone()),
                entry.get_int("count").unwrap_or(0),
            ))
        })
        .collect()
}

/// Reads `PackageOrder.CODEC` from `tag[key]`.
#[must_use]
pub fn read_big_stacks(tag: &NbtCompound, key: &str) -> Vec<BigItemStack> {
    tag.get_compound(key)
        .map_or_else(Vec::new, read_package_order_entries)
}

/// `PackageOrderWithCrafts.isEmpty`.
#[must_use]
pub fn order_is_empty(context: &NbtCompound) -> bool {
    read_big_stacks(context, "ordered_stacks").is_empty()
}

/// `PackageOrderWithCrafts.simple`: an order of plain stacks.
#[must_use]
pub fn simple_order_context(stacks: &[BigItemStack]) -> NbtCompound {
    let mut context = NbtCompound::new();
    context.put_compound("ordered_stacks", write_package_order(stacks));
    context.put_list("ordered_crafts", Vec::new());
    context
}

/// `PackageOrderWithCrafts.singleRecipe`: one craft of `pattern`.
#[must_use]
pub fn single_recipe_context(pattern: &[BigItemStack]) -> NbtCompound {
    let mut craft = NbtCompound::new();
    craft.put_compound("pattern", write_package_order(pattern));
    craft.put_int("count", 1);
    let mut context = NbtCompound::new();
    context.put_compound("ordered_stacks", write_package_order(&[]));
    context.put_list("ordered_crafts", vec![NbtTag::Compound(craft)]);
    context
}

/// Reads `create:package_order_data` from `stack`, if present.
#[must_use]
pub fn get_order_data(stack: &ItemStack) -> Option<OrderData> {
    let id = mods::data_component_type_id(PACKAGE_ORDER_DATA)?;
    let NbtTag::Compound(tag) = stack
        .modded
        .iter()
        .find(|c| c.type_id == id)
        .and_then(|c| c.value.as_ref())?
    else {
        return None;
    };
    Some(OrderData {
        order_id: tag.get_int("order_id").unwrap_or(-1),
        link_index: tag.get_int("link_index").unwrap_or(0),
        is_final_link: tag.get_bool("is_final_link").unwrap_or(false),
        fragment_index: tag.get_int("fragment_index").unwrap_or(0),
        is_final: tag.get_bool("is_final").unwrap_or(false),
        order_context: tag.get_compound("order_context").cloned(),
    })
}

/// `PackageItem.isPackage`.
#[must_use]
pub fn is_package(stack: &ItemStack) -> bool {
    if stack.is_empty() {
        return false;
    }
    let key = stack.item.namespaced_key();
    ALL_BOXES.contains(&key.as_ref())
}

/// `PackageStyles.getDefaultBox`: first standard cardboard box (`12x12`).
#[must_use]
pub fn default_box() -> ItemStack {
    Item::from_registry_key(STANDARD_BOXES[0])
        .map_or_else(|| ItemStack::EMPTY.clone(), |item| ItemStack::new(1, item))
}

/// `PackageStyles.getRandomBox`: picks a standard box (or rare at 1/7500).
#[must_use]
pub fn random_box() -> ItemStack {
    let name = if rand::random::<u32>().is_multiple_of(7500) {
        RARE_BOXES[rand::random::<u32>() as usize % RARE_BOXES.len()]
    } else {
        STANDARD_BOXES[rand::random::<u32>() as usize % STANDARD_BOXES.len()]
    };
    Item::from_registry_key(name).map_or_else(default_box, |item| ItemStack::new(1, item))
}

/// `PackageItem.getAddress`.
#[must_use]
pub fn get_address(stack: &ItemStack) -> String {
    let Some(id) = mods::data_component_type_id(PACKAGE_ADDRESS) else {
        return String::new();
    };
    stack
        .modded
        .iter()
        .find(|component| component.type_id == id)
        .and_then(|component| match component.value.as_ref() {
            Some(NbtTag::String(text)) => Some(text.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

/// `PackageItem.addAddress`.
pub fn set_address(stack: &mut ItemStack, address: &str) {
    if let Some(id) = mods::data_component_type_id(PACKAGE_ADDRESS) {
        stack.set_modded_component(id, NbtTag::String(address.into()));
    }
}

/// `PackageItem.clearAddress`.
pub fn clear_address(stack: &mut ItemStack) {
    if let Some(id) = mods::data_component_type_id(PACKAGE_ADDRESS) {
        stack.modded.retain(|component| component.type_id != id);
    }
}

/// `PackageItem.getContents`: reads the up to 9 stacks inside `box_stack`.
#[must_use]
pub fn get_contents(box_stack: &ItemStack) -> Vec<ItemStack> {
    let Some(id) = mods::data_component_type_id(PACKAGE_CONTENTS) else {
        return Vec::new();
    };
    let Some(NbtTag::List(entries)) = box_stack
        .modded
        .iter()
        .find(|component| component.type_id == id)
        .and_then(|component| component.value.as_ref())
    else {
        return Vec::new();
    };
    let mut stacks = Vec::new();
    for entry in entries {
        if let NbtTag::Compound(entry) = entry
            && let Some(item_nbt) = entry.get_compound("item")
            && let Some(stack) = ItemStack::read_item_stack(item_nbt)
            && !stack.is_empty()
        {
            stacks.push(stack);
        }
    }
    stacks
}

/// `PackageItem.containing`: packs `stacks` (up to 9) into a fresh package box.
#[must_use]
pub fn containing(stacks: &[ItemStack]) -> ItemStack {
    let mut box_stack = random_box();
    let Some(id) = mods::data_component_type_id(PACKAGE_CONTENTS) else {
        return box_stack;
    };
    let mut entries = Vec::new();
    for (slot, stack) in stacks.iter().take(PACKAGE_SLOTS).enumerate() {
        if stack.is_empty() {
            continue;
        }
        let mut item_nbt = NbtCompound::new();
        stack.write_item_stack(&mut item_nbt);
        let mut entry = NbtCompound::new();
        entry.put_int("slot", slot as i32);
        entry.put_compound("item", item_nbt);
        entries.push(NbtTag::Compound(entry));
    }
    box_stack.set_modded_component(id, NbtTag::List(entries));
    box_stack
}

/// `PackageItem.matchAddress(ItemStack, String)`.
#[must_use]
pub fn match_package_address(box_stack: &ItemStack, address: &str) -> bool {
    match_address(&get_address(box_stack), address)
}

/// `PackageItem.matchAddress(String, String)` with Create/Catnip `Glob`
/// wildcard support (`*`, `?`, `[abc]`, `[!abc]`, `{a,b}`, `\`).
#[must_use]
pub fn match_address(box_address: &str, address: &str) -> bool {
    let box_blank = box_address.trim().is_empty();
    let addr_blank = address.trim().is_empty();
    if addr_blank {
        return box_blank;
    }
    if address == "*" || box_address == "*" {
        return true;
    }
    if address == box_address {
        return true;
    }
    glob_matches(box_address, address) || glob_matches(address, box_address)
}

/// Evaluates Catnip `Glob` patterns (`*`, `?`, `[a-z]`, `[!a-z]`, `{a,b}`, `\`)
/// against `text` without dynamic regex compilation.
fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    glob_step(&pat, &txt, 0)
}

fn glob_step(pat: &[char], txt: &[char], depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    match pat.first() {
        None => txt.is_empty(),
        Some(&'*') => {
            // Collapse consecutive `*`.
            let mut rest = &pat[1..];
            while rest.first() == Some(&'*') {
                rest = &rest[1..];
            }
            for i in 0..=txt.len() {
                if glob_step(rest, &txt[i..], depth + 1) {
                    return true;
                }
            }
            false
        }
        Some(&'?') => !txt.is_empty() && glob_step(&pat[1..], &txt[1..], depth + 1),
        Some(&'\\') => {
            let Some(&lit) = pat.get(1) else {
                return false;
            };
            txt.first() == Some(&lit) && glob_step(&pat[2..], &txt[1..], depth + 1)
        }
        Some(&'[') => {
            let Some(&ch) = txt.first() else {
                return false;
            };
            let Some((matched, end)) = match_char_class(&pat[1..], ch) else {
                return false;
            };
            matched && glob_step(&pat[1 + end..], &txt[1..], depth + 1)
        }
        Some(&'{') => {
            let Some((alts, end)) = split_braces(&pat[1..]) else {
                return false;
            };
            let tail = &pat[1 + end..];
            for alt in alts {
                let mut combined = Vec::with_capacity(alt.len() + tail.len());
                combined.extend_from_slice(alt);
                combined.extend_from_slice(tail);
                if glob_step(&combined, txt, depth + 1) {
                    return true;
                }
            }
            false
        }
        Some(&c) => txt.first() == Some(&c) && glob_step(&pat[1..], &txt[1..], depth + 1),
    }
}

const fn match_char_class(pat: &[char], ch: char) -> Option<(bool, usize)> {
    let mut i = 0;
    let negate = matches!(pat.first(), Some(&'!' | &'^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    while i < pat.len() {
        if pat[i] == ']' {
            return Some((matched != negate, i + 1));
        }
        if i + 2 < pat.len() && pat[i + 1] == '-' && pat[i + 2] != ']' {
            if ch >= pat[i] && ch <= pat[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == pat[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn split_braces(pat: &[char]) -> Option<(Vec<&[char]>, usize)> {
    let mut alts = Vec::new();
    let mut start = 0;
    let mut nested = 0usize;
    for (i, &c) in pat.iter().enumerate() {
        match c {
            '{' => nested += 1,
            '}' if nested == 0 => {
                alts.push(&pat[start..i]);
                return Some((alts, i + 1));
            }
            '}' => nested -= 1,
            ',' if nested == 0 => {
                alts.push(&pat[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// Unpacks a package held in `hand` into the player's inventory and plays
/// `create:package_pop`.
fn unpack_in_hand(player: &Player, item: &mut ItemStack, hand: Hand) {
    let contents = get_contents(item);
    item.decrement(1);
    let inventory = player.inventory();
    let slot_index = match hand {
        Hand::Right => inventory.get_selected_slot() as usize,
        Hand::Left => PlayerInventory::OFF_HAND_SLOT,
    };
    player.sync_hand_slot(slot_index, item.clone());
    inventory.set_stack_in_hand(hand, item.clone());

    for stack in contents {
        offer_or_drop_stack(player, stack);
    }

    let world = player.world();
    play_named_sound(
        &world,
        PACKAGE_POP_SOUND,
        SoundCategory::Blocks,
        &player.get_entity().pos.load(),
        1.0,
        1.0,
        None,
    );
}

/// Create's `PackageItem`: right-click in air or sneak-right-click a block to
/// pop open the package and receive its contents.
pub struct PackageItem;

impl ItemMetadata for PackageItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &ALL_BOXES)
    }
}

impl ItemBehaviour for PackageItem {
    fn normal_use(&self, _item: &Item, player: &Player) {
        let inventory = player.inventory();
        let mut held = inventory.held_item();
        if is_package(&held) {
            unpack_in_hand(player, &mut held, Hand::Right);
        }
    }

    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        _location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if player.get_entity().is_sneaking() {
            unpack_in_hand(player, item, Hand::Right);
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_matching_follows_create_glob_rules() {
        assert!(match_address("", ""));
        assert!(match_address("  ", ""));
        assert!(!match_address("home", ""));
        assert!(!match_address("", "home"));
        assert!(match_address("anything", "*"));
        assert!(match_address("*", "anything"));
        assert!(match_address("storage", "storage"));
        assert!(!match_address("storage", "Storage"));
        assert!(match_address("storage-1", "storage-*"));
        assert!(match_address("storage-*", "storage-42"));
        assert!(match_address("bay3", "bay?"));
        assert!(!match_address("bay12", "bay?"));
        assert!(match_address("ore_iron", "ore_{iron,gold}"));
        assert!(!match_address("ore_copper", "ore_{iron,gold}"));
        assert!(match_address("zone_b", "zone_[a-c]"));
        assert!(!match_address("zone_b", "zone_[!a-c]"));
    }
}
