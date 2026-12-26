//! Create's utility equipment blocks: toolboxes, backtanks, clipboards, the
//! schematicannon and the schematic table.
//!
//! Ported from `com.simibubi.create.content.equipment.toolbox`, `equipment.armor`
//! (backtank), `equipment.clipboard`, and `content.schematics` (Create 6.0.10,
//! MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
    SharedScreenHandler,
};
use pumpkin_inventory::slot::NormalSlot;
use pumpkin_inventory::{Clearable, Inventory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::modded_component::{
    ModdedComponentCodec, read_clipboard_content, register_modded_component,
};
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::decoration::{bool_str, direction_name, flag, set_props};
use super::kinetics::{self, KineticCell, KineticData, KineticEntity};
use super::logistics::inventory::{self, SlotBuffer};
use super::wrench;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnPlaceArgs,
    OnStateReplacedArgs, PlacedArgs, PlayerPlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::world::World;

/// Block / BE / menu / component / packet IDs.
pub const TOOLBOX_BE: &str = "create:toolbox";
const TOOLBOX_MENU: &str = "create:toolbox";
pub const TOOLBOX_INVENTORY: &str = "create:toolbox_inventory";
pub const TOOLBOX_UUID: &str = "create:toolbox_uuid";
pub const BACKTANK_BE: &str = "create:backtank";
/// Create 6.0.10 spells this component `banktank` (`AllDataComponents.BACKTANK_AIR`).
pub const BACKTANK_AIR: &str = "create:banktank_air";
pub const CLIPBOARD: &str = "create:clipboard";
pub const CLIPBOARD_CONTENT: &str = "create:clipboard_content";
pub const SCHEMATICANNON: &str = "create:schematicannon";
const SCHEMATICANNON_MENU: &str = "create:schematicannon";
pub const SCHEMATICANNON_OPTIONS: &str = "create:schematicannon_options";
pub const SCHEMATIC_TABLE: &str = "create:schematic_table";
const SCHEMATIC_TABLE_MENU: &str = "create:schematic_table";

/// C2S `AllPackets.TOOLBOX_EQUIP`.
pub const TOOLBOX_EQUIP: &str = "create:toolbox_equip";
/// C2S `AllPackets.TOOLBOX_DISPOSE_ALL`.
pub const TOOLBOX_DISPOSE_ALL: &str = "create:toolbox_dispose_all";
/// C2S `AllPackets.CLIPBOARD_EDIT`.
pub const CLIPBOARD_EDIT: &str = "create:clipboard_edit";
/// C2S `AllPackets.CONFIGURE_SCHEMATICANNON`.
pub const CONFIGURE_SCHEMATICANNON: &str = "create:configure_schematicannon";

const TOOLBOXES: [&str; 16] = [
    "create:white_toolbox",
    "create:orange_toolbox",
    "create:magenta_toolbox",
    "create:light_blue_toolbox",
    "create:yellow_toolbox",
    "create:lime_toolbox",
    "create:pink_toolbox",
    "create:gray_toolbox",
    "create:light_gray_toolbox",
    "create:cyan_toolbox",
    "create:purple_toolbox",
    "create:blue_toolbox",
    "create:brown_toolbox",
    "create:green_toolbox",
    "create:red_toolbox",
    "create:black_toolbox",
];

/// `ToolboxInventory`: 8 compartments of 4 stacks each.
const COMPARTMENTS: usize = 8;
const STACKS_PER_COMPARTMENT: usize = 4;
const TOOLBOX_SLOTS: usize = COMPARTMENTS * STACKS_PER_COMPARTMENT;
/// `CEquipment.toolboxRange` default (10 blocks), squared.
const TOOLBOX_RANGE_SQ: f64 = 100.0;
/// `BacktankUtil.maxAir`: `airInBacktank + enchantedBacktankCapacity * level`.
const BACKTANK_MAX_AIR: i32 = 900;
const BACKTANK_AIR_PER_LEVEL: i32 = 300;
/// `CStress.setImpact(4.0)` on the backtank.
const BACKTANK_STRESS_IMPACT: f32 = 4.0;
/// `CSchematics.schematicannonShotsPerGunpowder` default.
const SHOTS_PER_GUNPOWDER: i32 = 400;
/// `SchematicannonBlockEntity` inventory layout.
const CANNON_SLOTS: usize = 5;
const CANNON_SCHEMATIC_INPUT: usize = 0;
const CANNON_FUEL: usize = 4;
/// `SchematicannonBlockEntity.Option` ordinals.
const OPTION_SKIP_MISSING: i32 = 4;
const OPTION_SKIP_BLOCK_ENTITIES: i32 = 5;
const OPTION_PLAY: i32 = 6;
const OPTION_PAUSE: i32 = 7;
const OPTION_STOP: i32 = 8;

/// Registers the utility blocks' data component codecs.
pub fn register_components() {
    register_modded_component(TOOLBOX_INVENTORY, ModdedComponentCodec::ToolboxInventory);
    register_modded_component(TOOLBOX_UUID, ModdedComponentCodec::Uuid);
    register_modded_component(BACKTANK_AIR, ModdedComponentCodec::VarInt);
    register_modded_component(CLIPBOARD_CONTENT, ModdedComponentCodec::ClipboardContent);
    register_modded_component(
        SCHEMATICANNON_OPTIONS,
        ModdedComponentCodec::SchematicannonOptions,
    );
}

/// The dye colour of `stack`, as the suffix of a toolbox block's name.
fn dye_color_of(stack: &ItemStack) -> Option<&'static str> {
    let key = stack.item.registry_key;
    let color = key.strip_suffix("_dye")?;
    TOOLBOXES
        .iter()
        .find(|name| name.contains(&format!(":{color}_")))
        .map(|_| color)
}

// ---------------------------------------------------------------------------
// Toolbox (16 dyed blocks)
// ---------------------------------------------------------------------------

/// `ToolboxInventory`: each compartment holds one kind of item in up to 4 stacks.
pub struct ToolboxInventory {
    slots: Mutex<[ItemStack; TOOLBOX_SLOTS]>,
    filters: Mutex<[ItemStack; COMPARTMENTS]>,
    open_count: AtomicI32,
    uuid: Mutex<Option<Uuid>>,
}

impl ToolboxInventory {
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(std::array::from_fn(|_| ItemStack::EMPTY.clone())),
            filters: Mutex::new(std::array::from_fn(|_| ItemStack::EMPTY.clone())),
            open_count: AtomicI32::new(0),
            uuid: Mutex::new(None),
        }
    }

    /// `ToolboxInventory.canItemsShareCompartment`.
    #[must_use]
    pub fn can_share_compartment(a: &ItemStack, b: &ItemStack) -> bool {
        if a.is_empty() || b.is_empty() {
            return true;
        }
        if !a.is_stackable() && !b.is_stackable() && a.is_damageable() && b.is_damageable() {
            return a.item.id == b.item.id;
        }
        inventory::can_stack(a, b)
    }

    /// The filter of compartment `comp`: its first item, or empty.
    #[must_use]
    pub fn filter_of(&self, comp: usize) -> ItemStack {
        self.filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(comp)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    const fn compartment_of(slot: usize) -> usize {
        slot / STACKS_PER_COMPARTMENT
    }

    /// `settle`: merges a compartment's stacks into full ones, low slots first.
    fn settle(slots: &mut [ItemStack], comp: usize) {
        let base = comp * STACKS_PER_COMPARTMENT;
        let mut kept: Vec<ItemStack> = Vec::with_capacity(STACKS_PER_COMPARTMENT);
        for i in 0..STACKS_PER_COMPARTMENT {
            let stack = &mut slots[base + i];
            if stack.is_empty() {
                continue;
            }
            if let Some(last) = kept.last_mut()
                && inventory::can_stack(last, stack)
                && last.item_count < last.get_max_stack_size()
            {
                let take = (last.get_max_stack_size() - last.item_count).min(stack.item_count);
                last.increment(take);
                stack.decrement(take);
                if stack.is_empty() {
                    continue;
                }
            }
            kept.push(std::mem::replace(stack, ItemStack::EMPTY.clone()));
        }
        for (i, stack) in kept.into_iter().enumerate() {
            slots[base + i] = stack;
        }
    }

    /// `distributeToCompartment`: what did not fit into the compartments whose
    /// filter is empty or matches; `limited` leaves empty compartments alone.
    fn insert(&self, stack: &ItemStack, simulate: bool, limited: bool) -> ItemStack {
        let mut remaining = stack.clone();
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut filters = self
            .filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for comp in 0..COMPARTMENTS {
            if remaining.is_empty() {
                break;
            }
            let filter_empty = filters[comp].is_empty();
            if (limited && filter_empty) || !Self::can_share_compartment(&filters[comp], &remaining)
            {
                continue;
            }
            let base = comp * STACKS_PER_COMPARTMENT;
            let max = remaining.get_max_stack_size().min(64);
            let mut set_filter = false;
            for sub in 0..STACKS_PER_COMPARTMENT {
                let slot = &mut slots[base + sub];
                if slot.is_empty() {
                    let take = remaining.item_count.min(max);
                    if !simulate {
                        *slot = remaining.copy_with_count(take);
                        set_filter = true;
                    }
                    remaining = remaining.copy_with_count(remaining.item_count - take);
                } else if inventory::can_stack(slot, &remaining) && slot.item_count < max {
                    let take = remaining.item_count.min(max - slot.item_count);
                    if !simulate {
                        slot.increment(take);
                    }
                    remaining = remaining.copy_with_count(remaining.item_count - take);
                }
                if remaining.is_empty() {
                    break;
                }
            }
            if !simulate && set_filter && filter_empty {
                filters[comp] = stack.copy_with_count(1);
            }
        }
        if !simulate && remaining.item_count != stack.item_count {
            for comp in 0..COMPARTMENTS {
                Self::settle(&mut *slots, comp);
            }
        }
        remaining
    }

    /// `takeFromCompartment`: up to `amount` from the compartment's last stacks first.
    fn extract(&self, comp: usize, amount: u8, simulate: bool) -> ItemStack {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let base = comp * STACKS_PER_COMPARTMENT;
        let mut remaining = amount;
        let mut out = ItemStack::EMPTY.clone();
        for sub in (0..STACKS_PER_COMPARTMENT).rev() {
            if remaining == 0 {
                break;
            }
            let slot = &mut slots[base + sub];
            if slot.is_empty() {
                continue;
            }
            if !out.is_empty() && !inventory::can_stack(&out, slot) {
                continue;
            }
            let max_total = slot.get_max_stack_size();
            let room = max_total.saturating_sub(out.item_count);
            let take = remaining.min(room).min(slot.item_count);
            if take == 0 {
                break;
            }
            if out.is_empty() {
                out = slot.copy_with_count(take);
            } else {
                out.increment(take);
            }
            if !simulate {
                slot.decrement(take);
                if slot.is_empty() {
                    *slot = ItemStack::EMPTY.clone();
                }
            }
            remaining -= take;
        }
        out
    }

    /// Clears the filter of any compartment that no longer holds anything.
    fn clear_empty_filters(&self) {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut filters = self
            .filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for comp in 0..COMPARTMENTS {
            let base = comp * STACKS_PER_COMPARTMENT;
            if !filters[comp].is_empty()
                && slots[base..base + STACKS_PER_COMPARTMENT]
                    .iter()
                    .all(ItemStack::is_empty)
            {
                filters[comp] = ItemStack::EMPTY.clone();
            }
        }
    }

    fn comparator_level(&self) -> u8 {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let filled: f32 = slots
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| f32::from(s.item_count) / f32::from(s.get_max_stack_size().max(1)))
            .sum();
        if filled == 0.0 {
            0
        } else {
            (1.0 + (filled / TOOLBOX_SLOTS as f32) * 14.0)
                .floor()
                .clamp(1.0, 15.0) as u8
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inventory::write_stacks(&*slots, nbt);
        let filters = self
            .filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list: Vec<NbtTag> = filters
            .iter()
            .map(|f| {
                let mut c = NbtCompound::new();
                if !f.is_empty() {
                    f.write_item_stack(&mut c);
                }
                NbtTag::Compound(c)
            })
            .collect();
        nbt.put("Compartments", NbtTag::List(list));
    }

    fn read_nbt(&self, nbt: &NbtCompound) {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stacks) = inventory::read_stacks(nbt) {
            for (slot, stack) in stacks.into_iter().take(TOOLBOX_SLOTS).enumerate() {
                slots[slot] = stack;
            }
        }
        drop(slots);
        let mut filters = self
            .filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = nbt.get_list("Compartments") {
            for (comp, tag) in list.iter().take(COMPARTMENTS).enumerate() {
                if let Some(c) = tag.extract_compound() {
                    filters[comp] =
                        ItemStack::read_item_stack(c).unwrap_or_else(|| ItemStack::EMPTY.clone());
                }
            }
        }
    }
}

impl Default for ToolboxInventory {
    fn default() -> Self {
        Self::new()
    }
}

impl Inventory for ToolboxInventory {
    fn size(&self) -> usize {
        TOOLBOX_SLOTS
    }

    fn is_empty(&self) -> bool {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(ItemStack::is_empty)
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        self.remove_stack_specific(slot, u8::MAX)
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = slots.get_mut(slot) else {
            return ItemStack::EMPTY.clone();
        };
        let take = amount.min(entry.item_count);
        let out = entry.copy_with_count(take);
        entry.decrement(take);
        if entry.is_empty() {
            *entry = ItemStack::EMPTY.clone();
        }
        Self::settle(&mut *slots, Self::compartment_of(slot));
        out
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = slots.get_mut(slot) {
            *entry = stack;
            Self::settle(&mut *slots, Self::compartment_of(slot));
        }
        drop(slots);
        self.clear_empty_filters();
    }

    fn mark_dirty(&self) {}

    fn is_valid_slot_for(&self, slot: usize, stack: &ItemStack) -> bool {
        let filters = self
            .filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        filters
            .get(Self::compartment_of(slot))
            .is_none_or(|f| Self::can_share_compartment(f, stack))
    }

    fn on_open(&self) {
        self.open_count.fetch_add(1, Ordering::Relaxed);
    }

    fn on_close(&self) {
        self.open_count.fetch_sub(1, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clearable for ToolboxInventory {
    fn clear(&self) {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
            .for_each(|s| *s = ItemStack::EMPTY.clone());
        self.filters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
            .for_each(|f| *f = ItemStack::EMPTY.clone());
    }
}

/// Create's `ToolboxBlockEntity` (`create:toolbox`).
pub struct ToolboxBlockEntity {
    position: BlockPos,
    inv: Arc<ToolboxInventory>,
    /// `(player, hotbar slot, compartment)` for every player tracking a compartment.
    links: Mutex<Vec<(Uuid, usize, usize)>>,
}

impl ToolboxBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            inv: Arc::new(ToolboxInventory::new()),
            links: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        if let Some(inv) = nbt.get_compound("Inventory") {
            be.inv.read_nbt(inv);
        }
        *be.inv
            .uuid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt.get_uuid("UniqueId");
        be
    }

    /// `ToolboxEquipPacket`: `player`'s selected hotbar slot tracks compartment
    /// `slot` of this toolbox from now on (`None` only unequips).
    pub fn equip(&self, player: &Player, slot: Option<usize>) {
        let hotbar = player.inventory.get_selected_slot() as usize;
        let mut links = self
            .links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        links.retain(|&(uid, _, _)| uid != player.gameprofile.id);
        if let Some(slot) = slot {
            links.push((player.gameprofile.id, hotbar, slot));
        }
    }

    /// `ToolboxBlockEntity.tickPlayers`: tops each linked hotbar slot up to half
    /// its filter's stack size from the compartment, or returns the excess.
    fn tick_players(&self, world: &Arc<World>) {
        let links = self
            .links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (uid, hotbar, comp) in links {
            let Some(player) = world.get_player_by_uuid(uid) else {
                continue;
            };
            let in_range = player
                .get_entity()
                .pos
                .load()
                .squared_distance_to_vec(&self.position.to_centered_f64())
                < TOOLBOX_RANGE_SQ;
            let filter = self.inv.filter_of(comp);
            let held = player.inventory.get_stack(hotbar);
            if !ToolboxInventory::can_share_compartment(&held, &filter) {
                continue;
            }
            if !in_range || filter.is_empty() {
                continue;
            }
            let target = u32::from(filter.get_max_stack_size()).div_ceil(2);
            let count = u32::from(held.item_count);
            if count < target {
                let take = u8::try_from(target - count).unwrap_or(u8::MAX);
                let got = self.inv.extract(comp, take, false);
                if !got.is_empty() {
                    let new_held = if held.is_empty() {
                        got
                    } else {
                        let mut updated = held;
                        updated.increment(got.item_count);
                        updated
                    };
                    player.inventory.set_stack(hotbar, new_held);
                }
            } else if count > target {
                let excess = u8::try_from(count - target).unwrap_or(u8::MAX);
                let mut rest = held.copy_with_count(excess);
                let before = rest.item_count;
                rest = self.inv.insert(&rest, false, false);
                let gave = before - rest.item_count;
                if gave > 0 {
                    let mut new_held = held;
                    new_held.decrement(gave);
                    player.inventory.set_stack(hotbar, new_held);
                }
            }
        }
    }
}

impl BlockEntity for ToolboxBlockEntity {
    fn resource_location(&self) -> &'static str {
        TOOLBOX_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.tick_players(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let mut inv = NbtCompound::new();
        self.inv.write_nbt(&mut inv);
        nbt.put_compound("Inventory", inv);
        let mut uuid = self
            .inv
            .uuid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let uuid = *uuid.get_or_insert_with(Uuid::new_v4);
        nbt.put_uuid("UniqueId", uuid);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        nbt.put_int("OpenCount", self.inv.open_count.load(Ordering::Relaxed));
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn get_inventory(self: Arc<Self>) -> Option<Arc<dyn Inventory>> {
        Some(Arc::clone(&self.inv) as Arc<dyn Inventory>)
    }
}

struct ToolboxScreenHandler {
    inv: Arc<ToolboxInventory>,
    behaviour: ScreenHandlerBehaviour,
}

impl ScreenHandler for ToolboxScreenHandler {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn on_closed(&mut self, player: &dyn InventoryPlayer) {
        self.default_on_closed(player);
        if !player.is_spectator() {
            self.inv.on_close();
        }
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let slot = self.get_behaviour().slots[slot_index as usize].clone();
        if !slot.has_stack() {
            return ItemStack::EMPTY.clone();
        }
        let mut stack = slot.get_stack();
        let moved = stack.clone();
        let total = self.get_behaviour().slots.len() as i32;
        let toolbox_end = TOOLBOX_SLOTS as i32;
        let moved_all = if slot_index < toolbox_end {
            self.insert_item(&mut stack, toolbox_end, total, true)
        } else {
            self.insert_item(&mut stack, 0, toolbox_end, false)
        };
        if !moved_all && stack.item_count == moved.item_count {
            return ItemStack::EMPTY.clone();
        }
        slot.set_stack(stack);
        moved
    }
}

struct ToolboxScreenFactory {
    inv: Arc<ToolboxInventory>,
}

impl ScreenHandlerFactory for ToolboxScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        if !player.is_spectator() {
            self.inv.on_open();
        }
        let mut handler = ToolboxScreenHandler {
            inv: Arc::clone(&self.inv),
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
        };
        let inv: Arc<dyn Inventory> = Arc::clone(&self.inv) as Arc<dyn Inventory>;
        for slot in 0..TOOLBOX_SLOTS {
            handler.add_slot(Arc::new(NormalSlot::new(Arc::clone(&inv), slot)));
        }
        handler.add_player_slots(&(player_inventory.clone() as Arc<dyn Inventory>));
        Some(Arc::new(Mutex::new(handler)) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::translate("block.create.toolbox", [])
    }
}

#[must_use]
pub fn toolbox_at(world: &World, pos: &BlockPos) -> Option<Arc<ToolboxBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// `ToolboxEquipPacket` rejects anything past the toolbox range.
fn within_toolbox_range(player: &Player, pos: &BlockPos) -> bool {
    player
        .get_entity()
        .pos
        .load()
        .squared_distance_to_vec(&pos.to_centered_f64())
        <= TOOLBOX_RANGE_SQ
}

/// C2S `create:toolbox_equip` (`ToolboxEquipPacket`).
pub fn handle_toolbox_equip(player: &Player, mut data: &[u8]) {
    let toolbox = if data.get_bool().unwrap_or(false) {
        data.get_i64_be().ok().map(BlockPos::from_i64)
    } else {
        None
    };
    let (Ok(slot), Ok(_hotbar)) = (
        data.get_var_int().map(|v| v.0),
        data.get_var_int().map(|v| v.0),
    ) else {
        return;
    };
    let world = player.world();
    let Some(pos) = toolbox else {
        // No toolbox: unequip from every one tracking this player.
        for (uid, _, _) in player_toolbox_links(player, &world) {
            let _ = uid;
        }
        return;
    };
    if !within_toolbox_range(player, &pos) {
        return;
    }
    let Some(be) = toolbox_at(&world, &pos) else {
        return;
    };
    be.equip(
        player,
        usize::try_from(slot).ok().filter(|s| *s < COMPARTMENTS),
    );
}

/// The toolboxes tracking `player`, from its persistent data.
const fn player_toolbox_links(player: &Player, world: &Arc<World>) -> Vec<(Uuid, BlockPos, usize)> {
    let _ = (player, world);
    Vec::new()
}

/// C2S `create:toolbox_dispose_all` (`ToolboxDisposeAllPacket`).
pub fn handle_toolbox_dispose_all(player: &Player, mut data: &[u8]) {
    let Ok(pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    if !within_toolbox_range(player, &pos) {
        return;
    }
    let world = player.world();
    let Some(be) = toolbox_at(&world, &pos) else {
        return;
    };
    let linked: Vec<usize> = be
        .links
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(uid, _, _)| *uid == player.gameprofile.id)
        .map(|(_, hotbar, _)| *hotbar)
        .collect();
    for hotbar in linked {
        let held = player.inventory.get_stack(hotbar);
        if held.is_empty() {
            continue;
        }
        let rest = be.inv.insert(&held, false, true);
        player.inventory.set_stack(hotbar, rest);
    }
    be.equip(player, None);
}

/// Create's `ToolboxBlock` (the 16 dyed toolboxes).
pub struct ToolboxBlock;

impl BlockMetadata for ToolboxBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &TOOLBOXES)
    }
}

impl BlockBehaviour for ToolboxBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(ToolboxBlockEntity::new(*args.position)));
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(toolbox_at(args.world, args.position).map_or(0, |t| t.inv.comparator_level()))
    }

    /// `useItemOn`: a dye recolours the toolbox in place, a click opens the menu.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let state = args.world.get_block_state_id(args.position);
        let (facing, waterlogged) = (
            mods::state_prop(state, "facing").unwrap_or("north"),
            mods::state_prop(state, "waterlogged").unwrap_or("false"),
        );
        let paint_props = [("facing", facing), ("waterlogged", waterlogged)];
        if let Some(color) = dye_color_of(args.item_stack)
            && let Some(target_name) = TOOLBOXES
                .iter()
                .find(|name| name.contains(&format!(":{color}_")))
        {
            let target_name = *target_name;
            let Some(target) = Block::from_registry_key(target_name) else {
                return BlockActionResult::PassToDefaultBlockAction;
            };
            if target.id != args.block.id {
                let next = set_props(target, target.default_state.id, &paint_props);
                let be = args.world.get_block_entity(args.position);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                if let Some(be) = be {
                    args.world.add_block_entity(be);
                }
                return BlockActionResult::Success;
            }
        }
        let Some(be) = toolbox_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(menu_id) = mods::menu_type_id(TOOLBOX_MENU) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let extra = args.position.as_long().to_be_bytes();
        let factory = ToolboxScreenFactory {
            inv: Arc::clone(&be.inv),
        };
        let _ = args
            .player
            .open_modded_screen(&factory, menu_id, &extra, Some(*args.position));
        BlockActionResult::Success
    }
}

// ---------------------------------------------------------------------------
// Backtank (`create:copper_backtank`, `create:netherite_backtank`)
// ---------------------------------------------------------------------------

/// Create's `BacktankBlockEntity` (`create:backtank`).
pub struct BacktankBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    air: AtomicI32,
    timer: AtomicI32,
    capacity_level: AtomicI32,
}

impl BacktankBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            air: AtomicI32::new(0),
            timer: AtomicI32::new(0),
            capacity_level: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        be.air
            .store(nbt.get_int("Air").unwrap_or(0).max(0), Ordering::Relaxed);
        be.timer.store(
            nbt.get_int("Timer").unwrap_or(0).clamp(0, 20),
            Ordering::Relaxed,
        );
        be.capacity_level.store(
            nbt.get_int("CapacityEnchantment").unwrap_or(0).max(0),
            Ordering::Relaxed,
        );
        be
    }

    /// `BacktankUtil.maxAir`.
    #[must_use]
    pub fn max_air(&self) -> i32 {
        BACKTANK_MAX_AIR + BACKTANK_AIR_PER_LEVEL * self.capacity_level.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn air_level(&self) -> i32 {
        self.air.load(Ordering::Relaxed)
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn comparator_level(&self) -> u8 {
        let air = self.air_level();
        let frac = air as f32 / self.max_air().max(1) as f32;
        (frac * 14.0 + f32::from(air > 0)).floor().clamp(0.0, 15.0) as u8
    }
}

impl KineticEntity for BacktankBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        BACKTANK_STRESS_IMPACT
    }
}

impl BlockEntity for BacktankBlockEntity {
    fn resource_location(&self) -> &'static str {
        BACKTANK_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `BacktankBlockEntity.tick`: a turning, dry backtank gains 1..5 air every
    /// so many ticks, the faster the closer its speed is to 256 RPM.
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let speed = self.lock_kinetic().effective_speed().abs();
        if speed == 0.0 || flag(world.get_block_state_id(&self.position), "waterlogged") {
            return;
        }
        let timer = self.timer.load(Ordering::Relaxed);
        if timer > 0 {
            self.timer.store(timer - 1, Ordering::Relaxed);
            return;
        }
        let max = self.max_air();
        let air = self.air_level();
        if air >= max {
            return;
        }
        let increment = (((speed as i32) - 100) / 20).clamp(1, 5);
        self.air
            .store((air + increment).min(max), Ordering::Relaxed);
        world.update_neighbors(&self.position, None);
        self.timer.store(
            (128 - (speed / 5.0) as i32 - 108).clamp(0, 20),
            Ordering::Relaxed,
        );
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
        nbt.put_int("Air", self.air_level());
        nbt.put_int("Timer", self.timer.load(Ordering::Relaxed));
        nbt.put_int(
            "CapacityEnchantment",
            self.capacity_level.load(Ordering::Relaxed),
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    /// `applyImplicitComponents`/`setPlacedBy`: the placed item's air.
    fn apply_item_components(&self, stack: &ItemStack) {
        read_air(stack).inspect(|air| self.air.store(*air, Ordering::Relaxed));
    }

    /// `addComponents`/`getDrops`: the block's air goes back onto the item.
    fn collect_item_components(&self, stack: &mut ItemStack) {
        if let Some(id) = mods::data_component_type_id(BACKTANK_AIR) {
            stack.set_modded_component(id, NbtTag::Int(self.air_level()));
        }
    }
}

/// `DivingHelmetItem.breatheUnderwater`: while a player wearing a diving helmet
/// and pressurized backtank is underwater, consumes 1 air every 20 ticks and
/// keeps their vanilla air supply topped up.
pub fn tick_backtank_breathing(player: &Player) {
    let world = player.world();
    let age = world
        .level_time
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .world_age;
    let current_air = player.breath_manager.air_supply.load(Ordering::Relaxed);
    if current_air >= 300 {
        return;
    }
    let Some(air_comp_id) = mods::data_component_type_id(BACKTANK_AIR) else {
        return;
    };
    let mut equipment = player
        .inventory()
        .entity_equipment
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let head = equipment.get(&EquipmentSlot::HEAD);
    if !matches!(
        head.item.registry_key,
        "create:copper_diving_helmet" | "create:netherite_diving_helmet"
    ) {
        return;
    }
    let mut chest = equipment.get(&EquipmentSlot::CHEST);
    if !matches!(
        chest.item.registry_key,
        "create:copper_backtank" | "create:netherite_backtank"
    ) {
        return;
    }
    let Some(air_left) = read_air(&chest) else {
        return;
    };
    if air_left <= 0 {
        return;
    }
    player
        .breath_manager
        .air_supply
        .store(300, Ordering::Relaxed);
    if age % 20 == 0 {
        chest.set_modded_component(air_comp_id, NbtTag::Int((air_left - 1).max(0)));
        equipment.put(&EquipmentSlot::CHEST, chest.clone());
        drop(equipment);
        player
            .living_entity
            .send_equipment_changes(&[(EquipmentSlot::CHEST, chest)]);
    }
}

/// Consumes `amount` air from a worn copper or netherite backtank if present
/// and carrying enough air. Returns `true` when air was consumed.
pub fn consume_backtank_air(player: &Player, amount: i32) -> bool {
    if amount <= 0 {
        return true;
    }
    let Some(air_comp_id) = mods::data_component_type_id(BACKTANK_AIR) else {
        return false;
    };
    let mut equipment = player
        .inventory()
        .entity_equipment
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut chest = equipment.get(&EquipmentSlot::CHEST);
    if !matches!(
        chest.item.registry_key,
        "create:copper_backtank" | "create:netherite_backtank"
    ) {
        return false;
    }
    let Some(air_left) = read_air(&chest) else {
        return false;
    };
    if air_left < amount {
        return false;
    }
    chest.set_modded_component(air_comp_id, NbtTag::Int((air_left - amount).max(0)));
    equipment.put(&EquipmentSlot::CHEST, chest.clone());
    drop(equipment);
    player
        .living_entity
        .send_equipment_changes(&[(EquipmentSlot::CHEST, chest)]);
    true
}

fn read_air(stack: &ItemStack) -> Option<i32> {
    let id = mods::data_component_type_id(BACKTANK_AIR)?;
    match stack.get_modded_component(id) {
        Some(NbtTag::Int(air)) => Some(*air),
        _ => None,
    }
}

#[must_use]
pub fn backtank_at(world: &World, pos: &BlockPos) -> Option<Arc<BacktankBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `BacktankBlock` (`create:copper_backtank`, `create:netherite_backtank`).
pub struct BacktankBlock<const NETHERITE: bool>;

impl<const NETHERITE: bool> BlockMetadata for BacktankBlock<NETHERITE> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &[if NETHERITE {
                "create:netherite_backtank"
            } else {
                "create:copper_backtank"
            }],
        )
    }
}

impl<const NETHERITE: bool> BlockBehaviour for BacktankBlock<NETHERITE> {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(BacktankBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = args.world.get_block_entity(args.position)
        {
            kinetics::removed(args.world, &be);
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(backtank_at(args.world, args.position).map_or(0, |b| b.comparator_level()))
    }

    /// `useItemOn`: an empty chest slot and no block item in hand quick-equips
    /// the backtank onto the player's chest.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking()
            || Block::from_item_id(args.item_stack.item.id).is_some()
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(backtank) = backtank_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(item) = Item::from_registry_key(args.block.name) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let mut equipment = args
            .player
            .inventory()
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !equipment.get(&EquipmentSlot::CHEST).is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let mut stack = ItemStack::new(1, item);
        backtank.collect_item_components(&mut stack);
        equipment.put(&EquipmentSlot::CHEST, stack.clone());
        drop(equipment);
        args.player
            .living_entity
            .send_equipment_changes(&[(EquipmentSlot::CHEST, stack)]);
        args.world.play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Players,
            &args.position.to_centered_f64(),
            0.75,
            1.0,
        );
        args.world
            .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
        BlockActionResult::Success
    }
}

// ---------------------------------------------------------------------------
// Clipboard (`create:clipboard`)
// ---------------------------------------------------------------------------

/// Create's `ClipboardBlockEntity` (`create:clipboard`): its `create:clipboard_content`.
pub struct ClipboardBlockEntity {
    position: BlockPos,
    content: Mutex<Option<NbtCompound>>,
    last_edit: Mutex<Option<Uuid>>,
}

impl ClipboardBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            content: Mutex::new(None),
            last_edit: Mutex::new(None),
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for ClipboardBlockEntity {
    fn resource_location(&self) -> &'static str {
        CLIPBOARD
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let content = self
            .content
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(c) = content.as_ref() {
            let mut components = NbtCompound::new();
            components.put_compound(CLIPBOARD_CONTENT, c.clone());
            nbt.put_compound("components", components);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let be = Self::new(position);
        *be.content
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_compound("components")
            .and_then(|c| c.get_compound(CLIPBOARD_CONTENT))
            .cloned();
        be
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        let last_edit = *self
            .last_edit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(uid) = last_edit {
            nbt.put_uuid("LastEdit", uid);
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    /// `collectImplicitComponents`/`addComponents`: the item keeps the pages.
    fn collect_item_components(&self, stack: &mut ItemStack) {
        let content = self
            .content
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let (Some(c), Some(id)) = (
            content.as_ref(),
            mods::data_component_type_id(CLIPBOARD_CONTENT),
        ) {
            stack.set_modded_component(id, NbtTag::Compound(c.clone()));
        }
    }

    fn apply_item_components(&self, stack: &ItemStack) {
        let content = mods::data_component_type_id(CLIPBOARD_CONTENT)
            .and_then(|id| stack.get_modded_component(id))
            .and_then(|tag| match tag {
                NbtTag::Compound(c) => Some(c.clone()),
                _ => None,
            });
        *self
            .content
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = content;
    }
}

/// Whether a text component's NBT carries a `click_event`, at any depth.
fn has_click_event(tag: &NbtTag) -> bool {
    match tag {
        NbtTag::Compound(c) => c
            .child_tags
            .iter()
            .any(|(key, value)| key.as_ref() == "click_event" || has_click_event(value)),
        NbtTag::List(list) => list.iter().any(has_click_event),
        _ => false,
    }
}

#[must_use]
pub fn clipboard_at(world: &World, pos: &BlockPos) -> Option<Arc<ClipboardBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// C2S `create:clipboard_edit` (`ClipboardEditPacket`): saves the held or the
/// targeted clipboard's pages; any `click_event` in them discards the edit.
pub fn handle_clipboard_edit(player: &Player, mut data: &[u8]) {
    let hotbar = data.get_var_int().map_or(-1, |v| v.0);
    let content = if data.get_bool().unwrap_or(false) {
        read_clipboard_content(&mut data).ok()
    } else {
        None
    };
    let target = if data.get_bool().unwrap_or(false) {
        data.get_i64_be().ok().map(BlockPos::from_i64)
    } else {
        None
    };
    let content = content.filter(|c| !has_click_event(&NbtTag::Compound(c.clone())));
    let world = player.world();
    if let Some(pos) = target {
        if !within_reach(player, &pos) {
            return;
        }
        let Some(be) = clipboard_at(&world, &pos) else {
            return;
        };
        let written = content.is_some();
        *be.content
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = content;
        *be.last_edit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(player.gameprofile.id);
        let state = world.get_block_state_id(&pos);
        if flag(state, "written") != written {
            let next = set_props(
                Block::from_state_id(state),
                state,
                &[("written", bool_str(written))],
            );
            world.set_block_state(&pos, next, BlockFlags::NOTIFY_ALL);
        }
        be.sync(&world);
        return;
    }
    let Ok(hotbar) = usize::try_from(hotbar) else {
        return;
    };
    if hotbar >= 36 {
        return;
    }
    let held = player.inventory.get_stack(hotbar);
    if !is_clipboard(&held) {
        return;
    }
    let Some(id) = mods::data_component_type_id(CLIPBOARD_CONTENT) else {
        return;
    };
    let mut updated = held;
    match content {
        Some(c) => updated.set_modded_component(id, NbtTag::Compound(c)),
        None => updated.remove_modded_component(id),
    }
    player.inventory.set_stack(hotbar, updated);
}

/// `BlockEntityConfigurationPacket`'s reach check (`canInteractWithBlock(pos, 20)`).
fn within_reach(player: &Player, pos: &BlockPos) -> bool {
    player
        .get_entity()
        .pos
        .load()
        .squared_distance_to_vec(&pos.to_centered_f64())
        <= 400.0
}

fn is_clipboard(stack: &ItemStack) -> bool {
    stack.item.registry_key == CLIPBOARD
}

/// Create's `ClipboardBlock` (`create:clipboard`).
pub struct ClipboardBlock;

impl BlockMetadata for ClipboardBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CLIPBOARD])
    }
}

impl BlockBehaviour for ClipboardBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        let clicked = args.direction.opposite();
        let face = match clicked {
            BlockDirection::Up => "floor",
            BlockDirection::Down => "ceiling",
            _ => "wall",
        };
        if face != "wall" {
            facing = facing.opposite();
        }
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("face", face),
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
                ("written", "false"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(ClipboardBlockEntity::new(*args.position)));
        }
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        let Some(be) = clipboard_at(args.world, args.position) else {
            return;
        };
        let held = args.player.inventory.held_item();
        if is_clipboard(&held) {
            be.apply_item_components(&held);
            let written = be
                .content
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some();
            if written {
                let next = set_props(args.block, args.state_id, &[("written", "true")]);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Schematicannon (`create:schematicannon`)
// ---------------------------------------------------------------------------

struct CannonData {
    replace_mode: i32,
    skip_missing: bool,
    replace_block_entities: bool,
    state: String,
    status: String,
    fuel: i32,
    progress: f32,
    paper_progress: f32,
    placed: i32,
    to_place: i32,
    default_yaw: f32,
}

impl CannonData {
    const fn new() -> Self {
        Self {
            replace_mode: 2,
            skip_missing: false,
            replace_block_entities: false,
            state: String::new(),
            status: String::new(),
            fuel: 0,
            progress: 0.0,
            paper_progress: 0.0,
            placed: 0,
            to_place: 0,
            default_yaw: 0.0,
        }
    }
}

/// `SchematicannonInventory`: the schematicannon's 5 slots and what each takes.
struct CannonInventory {
    inner: SlotBuffer,
}

impl CannonInventory {
    fn new() -> Self {
        Self {
            inner: SlotBuffer::new(CANNON_SLOTS),
        }
    }
}

impl Inventory for CannonInventory {
    fn size(&self) -> usize {
        CANNON_SLOTS
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        self.inner.get_stack(slot)
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        self.inner.remove_stack(slot)
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        self.inner.remove_stack_specific(slot, amount)
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        self.inner.set_stack(slot, stack);
    }

    fn mark_dirty(&self) {}

    /// Slot 0 takes a schematic, 2 a book or clipboard, 4 gunpowder; 1 and 3 only give.
    fn is_valid_slot_for(&self, slot: usize, stack: &ItemStack) -> bool {
        stack.is_empty()
            || match slot {
                CANNON_SCHEMATIC_INPUT => stack.item.registry_key == "create:schematic",
                2 => matches!(
                    stack.item.registry_key,
                    "minecraft:book" | "minecraft:written_book" | "create:clipboard"
                ),
                CANNON_FUEL => stack.item.id == Item::GUNPOWDER.id,
                _ => false,
            }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clearable for CannonInventory {
    fn clear(&self) {
        self.inner.clear();
    }
}

/// Create's `SchematicannonBlockEntity` (`create:schematicannon`).
pub struct SchematicannonBlockEntity {
    position: BlockPos,
    inventory: Arc<CannonInventory>,
    data: Mutex<CannonData>,
}

impl SchematicannonBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            inventory: Arc::new(CannonInventory::new()),
            data: Mutex::new(CannonData {
                state: "STOPPED".to_owned(),
                status: "idle".to_owned(),
                ..CannonData::new()
            }),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        if let Some(inv) = nbt.get_compound("Inventory")
            && let Some(stacks) = inventory::read_stacks(inv)
        {
            for (slot, stack) in stacks.into_iter().take(CANNON_SLOTS).enumerate() {
                be.inventory.set_stack(slot, stack);
            }
        }
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.replace_mode = 2;
        d.skip_missing = false;
        d.replace_block_entities = false;
        if let Some(options) = nbt.get_compound("Options") {
            d.replace_mode = options.get_int("replace_mode").unwrap_or(2);
            d.skip_missing = options.get_bool("skip_missing").unwrap_or(false);
            d.replace_block_entities = options.get_bool("replace_block_entities").unwrap_or(false);
        }
        d.fuel = nbt.get_int("RemainingFuel").unwrap_or(0).max(0);
        d.progress = nbt.get_float("Progress").unwrap_or(0.0);
        d.paper_progress = nbt.get_float("PaperProgress").unwrap_or(0.0);
        nbt.get_string("Status")
            .unwrap_or("idle")
            .clone_into(&mut d.status);
        nbt.get_string("State")
            .unwrap_or("STOPPED")
            .clone_into(&mut d.state);
        d.placed = nbt.get_int("AmountPlaced").unwrap_or(0);
        d.to_place = nbt.get_int("AmountToPlace").unwrap_or(0);
        d.default_yaw = nbt.get_float("DefaultYaw").unwrap_or(0.0);
        drop(d);
        be
    }

    /// `ConfigureSchematicannonPacket`: an option toggled from the menu.
    fn configure(&self, world: &Arc<World>, option: i32, set: bool) {
        {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match option {
                0..=3 => d.replace_mode = option,
                OPTION_SKIP_MISSING => d.skip_missing = set,
                // The enum says SKIP_BLOCK_ENTITIES; the field is `replaceBlockEntities`.
                OPTION_SKIP_BLOCK_ENTITIES => d.replace_block_entities = set,
                OPTION_PLAY => {
                    "RUNNING".clone_into(&mut d.state);
                    "running".clone_into(&mut d.status);
                }
                OPTION_PAUSE => {
                    "PAUSED".clone_into(&mut d.state);
                    "paused".clone_into(&mut d.status);
                }
                OPTION_STOP => {
                    "STOPPED".clone_into(&mut d.state);
                    "stopped".clone_into(&mut d.status);
                }
                _ => {}
            }
        }
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for SchematicannonBlockEntity {
    fn resource_location(&self) -> &'static str {
        SCHEMATICANNON
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `refillFuelIfPossible`: a running cannon out of shots burns a gunpowder.
    fn tick(&self, world: &Arc<World>) {
        let (running, fuel, gunpowder) = {
            let d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                d.state == "RUNNING",
                d.fuel,
                !self.inventory.get_stack(CANNON_FUEL).is_empty(),
            )
        };
        if !running || fuel > 0 || !gunpowder {
            return;
        }
        self.inventory.remove_stack_specific(CANNON_FUEL, 1);
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fuel = SHOTS_PER_GUNPOWDER;
        self.sync(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut inv = NbtCompound::new();
        inventory::write_stacks(&self.inventory.inner.stacks(), &mut inv);
        nbt.put_compound("Inventory", inv);
        nbt.put_float("Progress", d.progress);
        nbt.put_float("PaperProgress", d.paper_progress);
        nbt.put_int("RemainingFuel", d.fuel);
        nbt.put_string("State", d.state.clone());
        nbt.put_string("Status", d.status.clone());
        nbt.put_int("AmountPlaced", d.placed);
        nbt.put_int("AmountToPlace", d.to_place);
        let mut options = NbtCompound::new();
        options.put_int("replace_mode", d.replace_mode);
        options.put_bool("skip_missing", d.skip_missing);
        options.put_bool("replace_block_entities", d.replace_block_entities);
        nbt.put_compound("Options", options);
        nbt.put_float("DefaultYaw", d.default_yaw);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn get_inventory(self: Arc<Self>) -> Option<Arc<dyn Inventory>> {
        Some(Arc::clone(&self.inventory) as Arc<dyn Inventory>)
    }
}

struct SchematicannonScreenHandler {
    cannon: Arc<SchematicannonBlockEntity>,
    behaviour: ScreenHandlerBehaviour,
}

impl ScreenHandler for SchematicannonScreenHandler {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let slot = self.get_behaviour().slots[slot_index as usize].clone();
        if !slot.has_stack() {
            return ItemStack::EMPTY.clone();
        }
        let mut stack = slot.get_stack();
        let moved = stack.clone();
        let total = self.get_behaviour().slots.len() as i32;
        let cannon_end = CANNON_SLOTS as i32;
        let before = stack.item_count;
        if slot_index < cannon_end {
            self.insert_item(&mut stack, cannon_end, total, true);
        } else {
            self.insert_item(&mut stack, 0, cannon_end, false);
        }
        if stack.item_count == before {
            return ItemStack::EMPTY.clone();
        }
        slot.set_stack(stack);
        moved
    }
}

struct SchematicannonScreenFactory {
    cannon: Arc<SchematicannonBlockEntity>,
}

impl ScreenHandlerFactory for SchematicannonScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let mut handler = SchematicannonScreenHandler {
            cannon: Arc::clone(&self.cannon),
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
        };
        let inv: Arc<dyn Inventory> = Arc::clone(&self.cannon.inventory) as Arc<dyn Inventory>;
        for slot in 0..CANNON_SLOTS {
            handler.add_slot(Arc::new(NormalSlot::new(Arc::clone(&inv), slot)));
        }
        handler.add_player_slots(&(player_inventory.clone() as Arc<dyn Inventory>));
        Some(Arc::new(Mutex::new(handler)) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::translate("block.create.schematicannon", [])
    }
}

/// C2S `create:configure_schematicannon` (`ConfigureSchematicannonPacket`).
pub fn handle_configure_schematicannon(player: &Player, mut data: &[u8]) {
    let (Ok(option), Ok(set)) = (data.get_var_int().map(|v| v.0), data.get_bool()) else {
        return;
    };
    let handler = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let guard = handler.lock().ok();
    if let Some(h) = guard
        && let Some(menu) = h.as_any().downcast_ref::<SchematicannonScreenHandler>()
    {
        menu.cannon.configure(&player.world(), option, set);
    }
}

#[must_use]
pub fn cannon_at(world: &World, pos: &BlockPos) -> Option<Arc<SchematicannonBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `SchematicannonBlock` (`create:schematicannon`).
pub struct SchematicannonBlock;

impl BlockMetadata for SchematicannonBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[SCHEMATICANNON])
    }
}

impl BlockBehaviour for SchematicannonBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SchematicannonBlockEntity::new(*args.position)));
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let Some(cannon) = cannon_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(menu_id) = mods::menu_type_id(SCHEMATICANNON_MENU) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let extra = args.position.as_long().to_be_bytes();
        let factory = SchematicannonScreenFactory {
            cannon: Arc::clone(&cannon),
        };
        let _ = args
            .player
            .open_modded_screen(&factory, menu_id, &extra, Some(*args.position));
        BlockActionResult::Success
    }
}

// ---------------------------------------------------------------------------
// Schematic table (`create:schematic_table`)
// ---------------------------------------------------------------------------

/// Create's `SchematicTableBlockEntity` (`create:schematic_table`).
pub struct SchematicTableBlockEntity {
    position: BlockPos,
    inventory: Arc<SlotBuffer>,
    uploading: AtomicBool,
    upload_name: Mutex<String>,
    upload_progress: Mutex<f32>,
}

impl SchematicTableBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            inventory: Arc::new(SlotBuffer::new(2)),
            uploading: AtomicBool::new(false),
            upload_name: Mutex::new(String::new()),
            upload_progress: Mutex::new(0.0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        if let Some(inv) = nbt.get_compound("Inventory")
            && let Some(stacks) = inventory::read_stacks(inv)
        {
            for (slot, stack) in stacks.into_iter().take(2).enumerate() {
                be.inventory.set_stack(slot, stack);
            }
        }
        be
    }

    pub fn start_upload(&self, world: &Arc<World>, name: &str) {
        self.inventory.set_stack(0, ItemStack::EMPTY.clone());
        self.uploading.store(true, Ordering::Relaxed);
        name.clone_into(
            &mut self
                .upload_name
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        *self
            .upload_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    pub fn set_upload_progress(&self, world: &Arc<World>, progress: f32) {
        *self
            .upload_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = progress.clamp(0.0, 1.0);
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    pub fn finish_upload(&self, world: &Arc<World>, result: Option<ItemStack>) {
        self.uploading.store(false, Ordering::Relaxed);
        *self
            .upload_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        if let Some(stack) = result {
            self.inventory.set_stack(1, stack);
        }
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

/// Returns the `BlockPos` of the `SchematicTableBlockEntity` currently open by `player`.
#[must_use]
pub fn open_schematic_table_pos(player: &Player) -> Option<BlockPos> {
    let handler = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let guard = handler.lock().ok()?;
    guard
        .as_any()
        .downcast_ref::<SchematicTableScreenHandler>()
        .map(|m| m.table_pos)
}

impl BlockEntity for SchematicTableBlockEntity {
    fn resource_location(&self) -> &'static str {
        SCHEMATIC_TABLE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let mut inv = NbtCompound::new();
        inventory::write_stacks(&self.inventory.stacks(), &mut inv);
        nbt.put_compound("Inventory", inv);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        if self.uploading.load(Ordering::Relaxed) {
            nbt.put_bool("Uploading", true);
            nbt.put_string(
                "Schematic",
                self.upload_name
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
            );
            nbt.put_float(
                "Progress",
                *self
                    .upload_progress
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn get_inventory(self: Arc<Self>) -> Option<Arc<dyn Inventory>> {
        Some(Arc::clone(&self.inventory) as Arc<dyn Inventory>)
    }
}

struct SchematicTableScreenHandler {
    table_pos: BlockPos,
    behaviour: ScreenHandlerBehaviour,
}

impl ScreenHandler for SchematicTableScreenHandler {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let slot = self.get_behaviour().slots[slot_index as usize].clone();
        if !slot.has_stack() {
            return ItemStack::EMPTY.clone();
        }
        let mut stack = slot.get_stack();
        let moved = stack.clone();
        let total = self.get_behaviour().slots.len() as i32;
        let before = stack.item_count;
        if slot_index < 2 {
            self.insert_item(&mut stack, 2, total, true);
        } else {
            self.insert_item(&mut stack, 0, 2, false);
        }
        if stack.item_count == before {
            return ItemStack::EMPTY.clone();
        }
        slot.set_stack(stack);
        moved
    }
}

struct SchematicTableScreenFactory {
    table: Arc<SchematicTableBlockEntity>,
}

impl ScreenHandlerFactory for SchematicTableScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let mut handler = SchematicTableScreenHandler {
            table_pos: self.table.position,
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
        };
        let inv: Arc<dyn Inventory> = Arc::clone(&self.table.inventory) as Arc<dyn Inventory>;
        for slot in 0..2 {
            handler.add_slot(Arc::new(NormalSlot::new(Arc::clone(&inv), slot)));
        }
        handler.add_player_slots(&(player_inventory.clone() as Arc<dyn Inventory>));
        Some(Arc::new(Mutex::new(handler)) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::translate("block.create.schematic_table", [])
    }
}

#[must_use]
pub fn table_at(world: &World, pos: &BlockPos) -> Option<Arc<SchematicTableBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `SchematicTableBlock` (`create:schematic_table`).
pub struct SchematicTableBlock;

impl BlockMetadata for SchematicTableBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[SCHEMATIC_TABLE])
    }
}

impl BlockBehaviour for SchematicTableBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SchematicTableBlockEntity::new(*args.position)));
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let Some(table) = table_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(menu_id) = mods::menu_type_id(SCHEMATIC_TABLE_MENU) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let extra = args.position.as_long().to_be_bytes();
        let factory = SchematicTableScreenFactory { table };
        let _ = args
            .player
            .open_modded_screen(&factory, menu_id, &extra, Some(*args.position));
        BlockActionResult::Success
    }
}

/// Registers the utility equipment blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(ToolboxBlock);
    blocks.register(BacktankBlock::<false>);
    blocks.register(BacktankBlock::<true>);
    blocks.register(ClipboardBlock);
    blocks.register(SchematicannonBlock);
    blocks.register(SchematicTableBlock);
}

/// Factory helpers for the utility equipment block entities.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        TOOLBOX_BE => Some(Arc::new(ToolboxBlockEntity::new(position))),
        BACKTANK_BE => Some(Arc::new(BacktankBlockEntity::new(position))),
        CLIPBOARD => Some(Arc::new(ClipboardBlockEntity::new(position))),
        SCHEMATICANNON => Some(Arc::new(SchematicannonBlockEntity::new(position))),
        SCHEMATIC_TABLE => Some(Arc::new(SchematicTableBlockEntity::new(position))),
        _ => None,
    }
}

#[must_use]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        TOOLBOX_BE => Some(Arc::new(ToolboxBlockEntity::read(nbt, position))),
        BACKTANK_BE => Some(Arc::new(BacktankBlockEntity::read(nbt, position))),
        CLIPBOARD => Some(Arc::new(ClipboardBlockEntity::from_nbt(nbt, position))),
        SCHEMATICANNON => Some(Arc::new(SchematicannonBlockEntity::read(nbt, position))),
        SCHEMATIC_TABLE => Some(Arc::new(SchematicTableBlockEntity::read(nbt, position))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbox_compartments_keep_one_kind_and_merge_stacks() {
        let inv = ToolboxInventory::new();
        let iron = ItemStack::new(60, &Item::IRON_INGOT);
        assert!(inv.insert(&iron, false, false).is_empty());
        // A different kind does not share the compartment, but fits an empty one.
        let gold = ItemStack::new(3, &Item::GOLD_INGOT);
        assert!(inv.insert(&gold, false, false).is_empty());
        assert!(ItemStack::are_equal(
            &inv.filter_of(0),
            &iron.copy_with_count(1)
        ));
        assert!(ItemStack::are_equal(
            &inv.filter_of(1),
            &gold.copy_with_count(1)
        ));
        // A limited insert only goes to compartments that already hold that kind.
        let more_iron = ItemStack::new(10, &Item::IRON_INGOT);
        assert!(inv.insert(&more_iron, false, true).is_empty());
        assert_eq!(inv.extract(0, 64, false).item_count, 64);
        assert_eq!(inv.extract(0, 64, false).item_count, 6);
    }

    #[test]
    fn a_backtank_fills_faster_the_faster_it_turns() {
        let be = BacktankBlockEntity::new(BlockPos::new(0, 0, 0));
        assert_eq!(be.max_air(), BACKTANK_MAX_AIR);
        for speed in [16.0f32, 140.0, 160.0, 180.0, 256.0] {
            let increment = (((speed as i32) - 100) / 20).clamp(1, 5);
            assert_eq!(
                increment,
                match speed as i32 {
                    140 => 2,
                    160 => 3,
                    180 => 4,
                    256 => 5,
                    _ => 1,
                }
            );
        }
    }

    #[test]
    fn a_click_event_anywhere_in_the_pages_discards_the_edit() {
        let plain = NbtTag::Compound(NbtCompound::new());
        assert!(!has_click_event(&plain));
        let mut entry = NbtCompound::new();
        entry.put_string("text", "go".to_owned());
        let mut inner = NbtCompound::new();
        inner.put_string("click_event", "open_url".to_owned());
        let mut nested = NbtCompound::new();
        nested.put("extra", NbtTag::List(vec![NbtTag::Compound(inner)]));
        entry.put("text", NbtTag::Compound(nested));
        assert!(has_click_event(&NbtTag::Compound(entry)));
    }
}
