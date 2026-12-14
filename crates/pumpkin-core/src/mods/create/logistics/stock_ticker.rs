//! Create's stock ticker (`create:stock_ticker`), its stock keeper screens
//! and packets, ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.stockTicker`.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::screen::WindowType;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, BlockStateId, HorizontalFacingExt, mods,
};
use pumpkin_inventory::inventory::{Clearable, Inventory, SimpleInventory};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
};
use pumpkin_inventory::slot::Slot;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::modded_component::read_package_order;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use uuid::Uuid;

use super::inventory;
use super::package::{self, BigItemStack};
use super::stock_link::{self, InventorySummary, RequestType};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnPlaceArgs, PathComputationType, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::contraption::seat;
use crate::mods::create::decoration::set_props;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::packets::read_block_pos as read_wire_block_pos;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

pub const STOCK_TICKER: &str = "create:stock_ticker";
pub const STOCK_KEEPER_CATEGORY_MENU: &str = "create:stock_keeper_category";
pub const STOCK_KEEPER_REQUEST_MENU: &str = "create:stock_keeper_request";

/// Create's `AllPackets.LOGISTICS_STOCK_REQUEST` (C2S): a client asks for the
/// network's stock.
pub const LOGISTICS_STOCK_REQUEST: &str = "create:logistics_stock_request";
/// Create's `AllPackets.LOGISTICS_PACKAGE_REQUEST` (C2S): a player's order.
pub const LOGISTICS_PACKAGE_REQUEST: &str = "create:logistics_package_request";
/// Create's `AllPackets.CONFIGURE_STOCK_KEEPER_CATEGORIES` (C2S).
pub const CONFIGURE_STOCK_KEEPER_CATEGORIES: &str = "create:configure_stock_keeper_categories";
/// Create's `AllPackets.REFUND_STOCK_KEEPER_CATEGORY` (C2S).
pub const REFUND_STOCK_KEEPER_CATEGORY: &str = "create:refund_stock_keeper_category";
/// Create's `AllPackets.LOCK_STOCK_KEEPER` (C2S).
pub const LOCK_STOCK_KEEPER: &str = "create:lock_stock_keeper";
/// Create's `AllPackets.STOCK_KEEPER_HIDE_CATEGORY` (C2S).
pub const STOCK_KEEPER_HIDE_CATEGORY: &str = "create:stock_keeper_hide_category";
/// Create's `AllPackets.SUBMIT_GHOST_ITEM` (C2S): the category screen's filter slot.
pub const SUBMIT_GHOST_ITEM: &str = "create:submit_ghost_item";

/// `StockTickerBlockEntity.receivedPayments`: 27 slots.
const PAYMENT_SLOTS: usize = 27;
/// The most categories a stock ticker sorts its stock into.
const MAX_CATEGORIES: usize = 16;
/// `BlockEntityConfigurationPacket.maxRange`.
const CONFIG_RANGE: f64 = 20.0;
/// `LogisticalStockRequestPacket.maxRange`.
const STOCK_REQUEST_RANGE: f64 = 4096.0;
/// The most crafting entries an order from the wire may list.
const MAX_ORDER_CRAFTS: usize = 64;
/// The most category indices a hide packet may list.
const MAX_HIDDEN_INDICES: usize = 64;
/// The longest address an order may name; the stock keeper's field holds fewer.
const MAX_ADDRESS_LEN: usize = 256;

const STOCK_LINK_SOUND: &str = "create:stock_link";
const STOCK_TICKER_REQUEST_SOUND: &str = "create:stock_ticker_request";
const CONFIRM_SOUND: &str = "create:confirm";

const HORIZONTAL: [BlockDirection; 4] = [
    BlockDirection::North,
    BlockDirection::South,
    BlockDirection::West,
    BlockDirection::East,
];

/// `FilterItem`: Create's three filter items.
#[must_use]
pub fn is_filter_item(stack: &ItemStack) -> bool {
    !stack.is_empty()
        && (is_item(stack, "create:filter")
            || is_item(stack, "create:attribute_filter")
            || is_item(stack, "create:package_filter"))
}

struct TickerState {
    previously_used_address: String,
    categories: Vec<ItemStack>,
    hidden_categories: HashMap<Uuid, Vec<i32>>,
    active_links: i32,
}

/// Create's `StockTickerBlockEntity`: the order desk of a stock network.
pub struct StockTickerBlockEntity {
    position: BlockPos,
    freq_id: Mutex<Uuid>,
    added: AtomicBool,
    power: AtomicI32,
    state: Mutex<TickerState>,
    payments: Arc<SimpleInventory>,
    payments_tracker: inventory::VersionedInventoryTracker,
    changed: AtomicBool,
}

impl StockTickerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        let payments = Arc::new(SimpleInventory::new(PAYMENT_SLOTS));
        let payments_tracker = inventory::VersionedInventoryTracker::default();
        payments_tracker.await_new_version(&inventory::Container(payments.clone()), position);
        Self {
            position,
            freq_id: Mutex::new(Uuid::new_v4()),
            added: AtomicBool::new(false),
            power: AtomicI32::new(0),
            state: Mutex::new(TickerState {
                previously_used_address: String::new(),
                categories: Vec::new(),
                hidden_categories: HashMap::new(),
                active_links: 0,
            }),
            payments,
            payments_tracker,
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        if let Some(uuid) = nbt.get_uuid("Freq") {
            *be.freq_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = uuid;
        }
        be.added
            .store(nbt.get_bool("Added").unwrap_or(false), Ordering::Relaxed);
        be.power
            .store(nbt.get_int("Power").unwrap_or(0), Ordering::Relaxed);
        let mut state = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.get_string("PreviousAddress")
            .unwrap_or("")
            .clone_into(&mut state.previously_used_address);
        state.categories = nbt
            .get_list("Categories")
            .unwrap_or(&[])
            .iter()
            .filter_map(|tag| {
                let compound = tag.extract_compound()?;
                Some(
                    ItemStack::read_item_stack(compound)
                        .unwrap_or_else(|| ItemStack::EMPTY.clone()),
                )
            })
            .filter(|stack| stack.is_empty() || is_filter_item(stack))
            .collect();
        if let Some(payments) = nbt.get_compound("ReceivedPayments")
            && let Some(stacks) = inventory::read_stacks(payments)
        {
            for (slot, stack) in stacks.into_iter().take(PAYMENT_SLOTS).enumerate() {
                be.payments.set_stack(slot, stack);
            }
            be.payments_tracker
                .await_new_version(&inventory::Container(be.payments.clone()), position);
        }
        for tag in nbt.get_list("HiddenCategories").unwrap_or(&[]) {
            let Some(entry) = tag.extract_compound() else {
                continue;
            };
            let Some(id) = entry.get_uuid("Id") else {
                continue;
            };
            state
                .hidden_categories
                .insert(id, entry.get_int_array("Indices").unwrap_or(&[]).to_vec());
        }
        drop(state);
        be
    }

    #[must_use]
    pub fn freq_id(&self) -> Uuid {
        *self
            .freq_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Gives a freshly placed ticker the network its item was tuned to.
    pub fn set_freq(&self, freq: Uuid) {
        *self
            .freq_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = freq;
    }

    pub(super) fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `getRecentSummary` / `getAccurateSummary`: the stock of the network.
    /// The summaries are made on demand, so the two are the same.
    #[must_use]
    pub fn recent_summary(&self, world: &Arc<World>) -> InventorySummary {
        let summary = stock_link::summary_of_network(world, self.freq_id());
        let links = summary.contributing_links;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::mem::replace(&mut state.active_links, links) != links {
            self.changed.store(true, Ordering::Relaxed);
        }
        summary
    }

    /// `StockCheckingBlockEntity.broadcastPackageRequest`.
    pub fn broadcast_package_request(
        &self,
        world: &Arc<World>,
        order: &PackageOrder,
        address: &str,
    ) -> bool {
        let sent = stock_link::broadcast_package_request(
            world,
            self.freq_id(),
            RequestType::Player,
            &order.stacks,
            Some(order.context_nbt()),
            address,
        );
        address.clone_into(
            &mut self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .previously_used_address,
        );
        self.sync(world);
        sent
    }

    /// `isKeeperPresent`: somebody sits on a seat beside the ticker, on
    /// either of its two levels, or a blaze burner keeps it on the lower one.
    #[must_use]
    pub fn is_keeper_present(&self, world: &Arc<World>) -> bool {
        for y_offset in [0, 1] {
            for side in HORIZONTAL {
                let seat_pos = self.position.down_height(y_offset).offset(side.to_offset());
                if seat::occupied_seat_at(world, &seat_pos)
                    || (y_offset == 0
                        && crate::mods::create::kinetics::machines::burner::burner_at(
                            world, &seat_pos,
                        )
                        .is_some())
                {
                    return true;
                }
            }
        }
        false
    }

    fn categories(&self) -> Vec<ItemStack> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .categories
            .clone()
    }

    fn set_categories(&self, world: &Arc<World>, categories: Vec<ItemStack>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .categories = categories;
        self.sync(world);
    }

    /// `playEffect`.
    fn play_effect(&self, world: &Arc<World>) {
        stock_link::send_wifi_effect(world, self.position);
        play_named_sound(
            world,
            STOCK_LINK_SOUND,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            1.0,
            1.0,
            None,
        );
    }
}

impl BlockEntity for StockTickerBlockEntity {
    /// Syncs pending changes, including external `ReceivedPayments` transfers.
    fn tick(&self, world: &Arc<World>) {
        let handler = inventory::Container(self.payments.clone());
        let payments_changed = !self.payments_tracker.still_waiting(&handler, self.position);
        if payments_changed {
            self.payments_tracker
                .await_new_version(&handler, self.position);
        }
        if payments_changed || self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_uuid("Freq", self.freq_id());
        nbt.put_bool("Added", self.added.load(Ordering::Relaxed));
        nbt.put_int("Power", self.power.load(Ordering::Relaxed));
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_string("PreviousAddress", state.previously_used_address.clone());
        let mut payments = NbtCompound::new();
        let stacks: Vec<ItemStack> = (0..PAYMENT_SLOTS)
            .map(|slot| self.payments.get_stack(slot))
            .collect();
        inventory::write_stacks(&stacks, &mut payments);
        nbt.put_compound("ReceivedPayments", payments);
        let categories: Vec<NbtTag> = state
            .categories
            .iter()
            .map(|stack| {
                let mut tag = NbtCompound::new();
                if !stack.is_empty() {
                    stack.write_item_stack(&mut tag);
                }
                NbtTag::Compound(tag)
            })
            .collect();
        nbt.put_list("Categories", categories);
        let hidden: Vec<NbtTag> = state
            .hidden_categories
            .iter()
            .map(|(id, indices)| {
                let mut entry = NbtCompound::new();
                entry.put_uuid("Id", *id);
                entry.put("Indices", NbtTag::IntArray(indices.clone()));
                NbtTag::Compound(entry)
            })
            .collect();
        nbt.put_list("HiddenCategories", hidden);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        STOCK_TICKER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// The packet form also tells the client how many stock links feed it.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        nbt.put_int(
            "ActiveLinks",
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_links,
        );
        Some(nbt)
    }

    /// `Capabilities.ItemHandler.BLOCK`: the register.
    fn get_inventory(self: Arc<Self>) -> Option<Arc<dyn Inventory>> {
        Some(self.payments.clone())
    }

    /// `destroy`: payments and category filters drop.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let at = position.to_centered_f64();
        for slot in 0..PAYMENT_SLOTS {
            let stack = self.payments.remove_stack(slot);
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
        for stack in self.categories() {
            if is_filter_item(&stack) {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The stock ticker block entity at `position`.
#[must_use]
pub fn ticker_at(world: &World, position: &BlockPos) -> Option<Arc<StockTickerBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// A decoded `PackageOrderWithCrafts`.
#[derive(Clone, Default)]
pub struct PackageOrder {
    /// `orderedStacks`.
    pub stacks: Vec<BigItemStack>,
    /// `orderedCrafts`: each recipe's ingredients, and how many times.
    pub crafts: Vec<(Vec<BigItemStack>, i32)>,
}

impl PackageOrder {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.stacks.is_empty()
    }

    /// `PackageOrderWithCrafts.CODEC`: the `order_context` a package carries.
    #[must_use]
    pub fn context_nbt(&self) -> NbtCompound {
        let mut context = NbtCompound::new();
        context.put_compound("ordered_stacks", package::write_package_order(&self.stacks));
        let crafts: Vec<NbtTag> = self
            .crafts
            .iter()
            .map(|(pattern, count)| {
                let mut craft = NbtCompound::new();
                craft.put_compound("pattern", package::write_package_order(pattern));
                craft.put_int("count", *count);
                NbtTag::Compound(craft)
            })
            .collect();
        context.put_list("ordered_crafts", crafts);
        context
    }
}

// ---------------------------------------------------------------------------
// Stock keeper screens.
// ---------------------------------------------------------------------------

/// The category screen's filter slot (`InactiveItemHandlerSlot`): only Create's
/// filter items go in.
struct FilterSlot {
    inventory: Arc<dyn Inventory>,
    id: AtomicU8,
}

impl Slot for FilterSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        Arc::clone(&self.inventory)
    }

    fn get_index(&self) -> usize {
        0
    }

    fn set_id(&self, id: usize) {
        self.id.store(id as u8, Ordering::Relaxed);
    }

    fn mark_dirty(&self) {
        self.inventory.mark_dirty();
    }

    fn can_insert(&self, stack: &ItemStack) -> bool {
        stack.is_empty() || is_filter_item(stack)
    }
}

/// The proxy slot's one slot (`ItemStackHandler(1)`).
struct ProxyFilterInventory(Mutex<ItemStack>);

impl Inventory for ProxyFilterInventory {
    fn size(&self) -> usize {
        1
    }

    fn is_empty(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    fn get_stack(&self, _slot: usize) -> ItemStack {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_stack(&self, _slot: usize, stack: ItemStack) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = stack;
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        let taken = self.get_stack(slot);
        self.set_stack(slot, ItemStack::EMPTY.clone());
        taken
    }

    fn remove_stack_specific(&self, _slot: usize, amount: u8) -> ItemStack {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .split(amount)
    }

    fn mark_dirty(&self) {}

    fn is_valid_slot_for(&self, _slot: usize, stack: &ItemStack) -> bool {
        stack.is_empty() || is_filter_item(stack)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clearable for ProxyFilterInventory {
    fn clear(&self) {
        self.set_stack(0, ItemStack::EMPTY.clone());
    }
}

/// `StockKeeperCategoryMenu` (with its filter slot) and
/// `StockKeeperRequestMenu` (the player's slots alone).
struct KeeperScreenHandler {
    ticker: Weak<StockTickerBlockEntity>,
    proxy: Option<Arc<dyn Inventory>>,
    /// Filter items the screen's slot held and the client cleared since it
    /// was opened: what deleting a category that is not saved yet gives back.
    taken: Arc<Mutex<Vec<ItemStack>>>,
    behaviour: ScreenHandlerBehaviour,
}

impl ScreenHandler for KeeperScreenHandler {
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

    /// `StockKeeperCategoryMenu.quickMoveStack`; the request screen moves
    /// nothing.
    fn quick_move(&mut self, _player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        if self.proxy.is_none() {
            return ItemStack::EMPTY.clone();
        }
        let Ok(slot_index) = usize::try_from(slot_index) else {
            return ItemStack::EMPTY.clone();
        };
        let Some(slot) = self.get_behaviour().slots.get(slot_index).cloned() else {
            return ItemStack::EMPTY.clone();
        };
        if !slot.has_stack() {
            return ItemStack::EMPTY.clone();
        }
        let mut stack = slot.get_stack();
        let total = self.get_behaviour().slots.len() as i32;
        let moved_all = if slot_index == 0 {
            self.insert_item(&mut stack, 1, total, true)
        } else {
            self.insert_item(&mut stack, 0, 1, false)
        };
        if stack.is_empty() {
            slot.set_stack(ItemStack::EMPTY.clone());
        } else {
            slot.set_stack(stack.clone());
        }
        if moved_all {
            ItemStack::EMPTY.clone()
        } else {
            stack
        }
    }
}

struct KeeperScreenFactory {
    ticker: Weak<StockTickerBlockEntity>,
    proxy: Option<Arc<dyn Inventory>>,
}

impl ScreenHandlerFactory for KeeperScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<Arc<Mutex<dyn ScreenHandler>>> {
        let mut handler = KeeperScreenHandler {
            ticker: Weak::clone(&self.ticker),
            proxy: self.proxy.clone(),
            taken: Arc::new(Mutex::new(Vec::new())),
            behaviour: ScreenHandlerBehaviour::new(sync_id, Some(WindowType::Generic9x3)),
        };
        if let Some(proxy) = &self.proxy {
            handler.add_slot(Arc::new(FilterSlot {
                inventory: Arc::clone(proxy),
                id: AtomicU8::new(0),
            }));
        }
        let player_inv: Arc<dyn Inventory> = player_inventory.clone();
        handler.add_player_slots(&player_inv);
        Some(Arc::new(Mutex::new(handler)))
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::empty()
    }
}

/// The category screen the player has open: its ticker, filter slot and the
/// filters the slot gave up since.
struct OpenCategoryScreen {
    ticker: Weak<StockTickerBlockEntity>,
    proxy: Arc<dyn Inventory>,
    taken: Arc<Mutex<Vec<ItemStack>>>,
}

fn open_category_screen(player: &Player) -> Option<OpenCategoryScreen> {
    let handler = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let handler = handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let screen = handler.as_any().downcast_ref::<KeeperScreenHandler>()?;
    Some(OpenCategoryScreen {
        ticker: Weak::clone(&screen.ticker),
        proxy: Arc::clone(screen.proxy.as_ref()?),
        taken: Arc::clone(&screen.taken),
    })
}

/// `StockTickerBlock.useItemOn`: the ticker's own click gives the payments
/// out, or opens the category screen of the keeper beside it.
fn use_ticker(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    held: &ItemStack,
) -> BlockActionResult {
    if stock_link::is_logistically_linked_item(held) {
        return BlockActionResult::Pass;
    }
    let Some(ticker) = ticker_at(world, position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if !stock_link::may_interact(ticker.freq_id(), player) {
        player.send_system_message_raw(
            &TextComponent::translate("create.logistically_linked.protected", []),
            true,
        );
        return BlockActionResult::Success;
    }
    if !ticker.payments.is_empty() {
        for slot in 0..PAYMENT_SLOTS {
            let stack = ticker.payments.remove_stack(slot);
            if !stack.is_empty() {
                offer_or_drop_stack(player.as_ref(), stack);
            }
        }
        world.play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Players,
            &player.get_entity().pos.load(),
            0.2,
            1.0,
        );
        ticker.sync(world);
        return BlockActionResult::Success;
    }
    if ticker.is_keeper_present(world) {
        let Some(menu_id) = mods::menu_type_id(STOCK_KEEPER_CATEGORY_MENU) else {
            return BlockActionResult::Success;
        };
        let factory = KeeperScreenFactory {
            ticker: Arc::downgrade(&ticker),
            proxy: Some(Arc::new(ProxyFilterInventory(Mutex::new(
                ItemStack::EMPTY.clone(),
            )))),
        };
        let extra = position.as_long().to_be_bytes();
        let _ = player.open_modded_screen(&factory, menu_id, &extra, Some(*position));
    } else {
        player.send_system_message_raw(
            &TextComponent::translate("create.stock_ticker.keeper_missing", []),
            true,
        );
    }
    BlockActionResult::Success
}

/// `StockTickerInteractionHandler.interactWithLogisticsManagerAt`: opens the
/// request screen and sends the stock it lists.
fn open_request_screen(
    player: &Arc<Player>,
    ticker: &Arc<StockTickerBlockEntity>,
    world: &Arc<World>,
    position: BlockPos,
) {
    let Some(menu_id) = mods::menu_type_id(STOCK_KEEPER_REQUEST_MENU) else {
        return;
    };
    let freq = ticker.freq_id();
    let show_lock_option =
        stock_link::may_administrate(freq, player) && stock_link::is_lockable(freq);
    let locked = stock_link::is_locked(freq);
    let mut extra = Vec::with_capacity(10);
    extra.push(u8::from(show_lock_option));
    extra.push(u8::from(locked));
    extra.extend_from_slice(&position.as_long().to_be_bytes());
    let factory = KeeperScreenFactory {
        ticker: Arc::downgrade(ticker),
        proxy: None,
    };
    let _ = player.open_modded_screen(&factory, menu_id, &extra, Some(position));
    ticker
        .recent_summary(world)
        .divide_and_send_to(player, position);
    ticker.sync(world);
}

/// `StockTickerInteractionHandler.getStockTickerPosition`: the one stock
/// ticker beside a stock keeper (what sits on a Create seat), if there is
/// exactly one.
#[must_use]
fn stock_ticker_position(world: &World, target: &Arc<dyn EntityBase>) -> Option<BlockPos> {
    if !seat::rides_a_seat(target) || target.get_living_entity().is_none() {
        return None;
    }
    let pos = target.get_entity().block_pos.load();
    let mut found = None;
    let mut stations = 0;
    for side in HORIZONTAL {
        for y_offset in [0, 1] {
            let at = pos.offset(side.to_offset()).up_height(y_offset);
            if Block::from_state_id(world.get_block_state_id(&at)).name == STOCK_TICKER {
                found = Some(at);
                stations += 1;
            }
        }
    }
    (stations == 1).then_some(found).flatten()
}

/// `StockTickerInteractionHandler.interactWithLogisticsManager`: a player's
/// `EntityInteractSpecific` on the stock keeper opens the order screen.
/// Whether the interaction was the keeper's.
#[must_use]
pub fn interact_with_logistics_manager(player: &Arc<Player>, target: &Arc<dyn EntityBase>) -> bool {
    if player.is_spectator() {
        return false;
    }
    let world = player.world();
    stock_ticker_position(&world, target)
        .is_some_and(|position| interact_at_ticker(player, position))
}

/// `StockTickerInteractionHandler.interactWithLogisticsManagerAt`: the order
/// screen of the keeper's ticker, or the word that it is locked.
pub fn interact_at_ticker(player: &Arc<Player>, position: BlockPos) -> bool {
    if player.is_spectator() {
        return false;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return false;
    };
    if !stock_link::may_interact(ticker.freq_id(), player) {
        player.send_system_message_raw(
            &TextComponent::translate("create.stock_keeper.locked", []),
            true,
        );
        return true;
    }
    open_request_screen(player, &ticker, &world, position);
    true
}

// ---------------------------------------------------------------------------
// Packets.
// ---------------------------------------------------------------------------

/// `BlockEntityConfigurationPacket.handle`'s reach check.
fn reachable(player: &Player, position: &BlockPos, range: f64) -> bool {
    let world = player.world();
    world.level.is_chunk_loaded(&position.chunk_position())
        && world.block_within_reach(player, position, range)
}

/// `LogisticalStockRequestPacket`: sends the network's stock.
pub fn handle_stock_request(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_wire_block_pos(data, 0) else {
        return;
    };
    if player.is_spectator() || !reachable(player, &position, STOCK_REQUEST_RANGE) {
        return;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return;
    };
    ticker
        .recent_summary(&world)
        .divide_and_send_to(player, position);
    ticker.sync(&world);
}

/// `ByteBufCodecs.STRING_UTF8` off the front of `rest`, which moves past it.
fn read_utf8(rest: &mut &[u8], max_len: usize) -> Option<String> {
    let raw_len = usize::try_from(VarInt::decode(rest).ok()?.0).ok()?;
    if raw_len > max_len {
        return None;
    }
    let bytes = rest.get(..raw_len)?;
    *rest = rest.get(raw_len..)?;
    String::from_utf8(bytes.to_vec()).ok()
}

/// Reads a `PackageOrderWithCrafts` off the front of `rest`, which moves past it.
fn read_order(rest: &mut &[u8]) -> Option<PackageOrder> {
    let stacks = package::read_package_order_entries(&read_package_order(rest).ok()?);
    let crafts_len = usize::try_from(VarInt::decode(rest).ok()?.0).ok()?;
    if crafts_len > MAX_ORDER_CRAFTS {
        return None;
    }
    let mut crafts = Vec::with_capacity(crafts_len);
    for _ in 0..crafts_len {
        let pattern = package::read_package_order_entries(&read_package_order(rest).ok()?);
        crafts.push((pattern, VarInt::decode(rest).ok()?.0));
    }
    Some(PackageOrder { stacks, crafts })
}

/// `PackageOrderRequestPacket`: a player's order, broadcast to the packagers.
pub fn handle_package_request(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_wire_block_pos(data, 0) else {
        return;
    };
    let Some(rest) = data.get(8..) else {
        return;
    };
    let mut rest = rest;
    let Some(order) = read_order(&mut rest) else {
        return;
    };
    let Some(address) = read_utf8(&mut rest, MAX_ADDRESS_LEN) else {
        return;
    };
    let Some((&encode_requester, _)) = rest.split_first() else {
        return;
    };
    if player.is_spectator() || !reachable(player, &position, CONFIG_RANGE) {
        return;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return;
    };
    if encode_requester != 0 {
        // The redstone requester this order was to be saved on is not ported.
        if !order.is_empty() {
            play_named_sound(
                &world,
                CONFIRM_SOUND,
                SoundCategory::Blocks,
                &position.to_centered_f64(),
                1.0,
                1.0,
                None,
            );
        }
        player.close_handled_screen();
        return;
    }
    if !order.is_empty() {
        play_named_sound(
            &world,
            STOCK_TICKER_REQUEST_SOUND,
            SoundCategory::Blocks,
            &position.to_centered_f64(),
            1.0,
            1.0,
            None,
        );
        ticker.play_effect(&world);
    }
    ticker.broadcast_package_request(&world, &order, &address);
}

/// `StockKeeperCategoryEditPacket`: the categories of the category screen.
pub fn handle_categories(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_wire_block_pos(data, 0) else {
        return;
    };
    let Some(rest) = data.get(8..) else {
        return;
    };
    let mut rest = rest;
    let Ok(raw_len) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(raw_len) = usize::try_from(raw_len.0) else {
        return;
    };
    if raw_len > MAX_CATEGORIES {
        return;
    }
    let mut categories = Vec::with_capacity(raw_len);
    for _ in 0..raw_len {
        let Ok(stack) = ItemStackSerializer::read(&mut rest) else {
            return;
        };
        categories.push(stack.to_stack());
    }
    if player.is_spectator() || !reachable(player, &position, CONFIG_RANGE) {
        return;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return;
    };
    categories.retain(|stack| stack.is_empty() || is_filter_item(stack));
    ticker.set_categories(&world, categories);
}

/// Same filter item and modded filter rules, ignoring `CustomName` which the
/// category editor rewrites on the client before saving.
fn same_filter_item(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item
        && a.modded.len() == b.modded.len()
        && a.modded.iter().all(|component| {
            b.modded
                .iter()
                .any(|other| other.type_id == component.type_id && other.value == component.value)
        })
}

/// `StockKeeperCategoryRefundPacket`: the filter item of a category the
/// player deleted goes back to them.
pub fn handle_refund(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_wire_block_pos(data, 0) else {
        return;
    };
    let Some(mut rest) = data.get(8..) else {
        return;
    };
    let Ok(filter) = ItemStackSerializer::read(&mut rest) else {
        return;
    };
    let filter = filter.to_stack();
    if player.is_spectator() || !reachable(player, &position, CONFIG_RANGE) {
        return;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return;
    };
    if !is_filter_item(&filter) {
        return;
    }
    let from_screen = open_category_screen(player).is_some_and(|open| {
        if !open
            .ticker
            .upgrade()
            .is_some_and(|screen| screen.get_position() == position)
        {
            return false;
        }
        let mut taken = open
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        taken
            .iter()
            .position(|stack| same_filter_item(stack, &filter))
            .is_some_and(|index| {
                taken.swap_remove(index);
                true
            })
    });
    let saved = ticker
        .categories()
        .iter()
        .any(|stack| same_filter_item(stack, &filter));
    if from_screen || saved {
        offer_or_drop_stack(player.as_ref(), filter);
    }
}

/// `StockKeeperLockPacket`.
pub fn handle_lock(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_wire_block_pos(data, 0) else {
        return;
    };
    let Some((&lock, _)) = data.split_last() else {
        return;
    };
    if player.is_spectator() || !reachable(player, &position, CONFIG_RANGE) {
        return;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return;
    };
    if stock_link::may_administrate(ticker.freq_id(), player) {
        stock_link::set_locked(ticker.freq_id(), lock != 0);
    }
}

/// `StockKeeperCategoryHidingPacket`: which categories this player folded away.
pub fn handle_hide_categories(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_wire_block_pos(data, 0) else {
        return;
    };
    let Some(mut rest) = data.get(8..) else {
        return;
    };
    let Ok(raw_len) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(raw_len) = usize::try_from(raw_len.0) else {
        return;
    };
    if raw_len > MAX_HIDDEN_INDICES {
        return;
    }
    let mut indices = Vec::with_capacity(raw_len);
    for _ in 0..raw_len {
        let Some((bytes, after)) = rest.split_at_checked(4) else {
            return;
        };
        let Ok(bytes): Result<[u8; 4], _> = bytes.try_into() else {
            return;
        };
        indices.push(i32::from_be_bytes(bytes));
        rest = after;
    }
    if player.is_spectator() || !reachable(player, &position, CONFIG_RANGE) {
        return;
    }
    let world = player.world();
    let Some(ticker) = ticker_at(&world, &position) else {
        return;
    };
    {
        let mut state = ticker
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if indices.is_empty() {
            state.hidden_categories.remove(&player.gameprofile.id);
        } else {
            state
                .hidden_categories
                .insert(player.gameprofile.id, indices);
        }
    }
    ticker.sync(&world);
}

/// `GhostItemSubmitPacket` (`create:submit_ghost_item`): dispatches to an open
/// redstone requester, factory gauge, or stock keeper category ghost menu.
pub fn handle_ghost_item(player: &Arc<Player>, data: &[u8]) {
    if data.len() < 4 {
        return;
    }
    let split = data.len() - 4;
    let Ok(slot_bytes): Result<[u8; 4], _> = data[split..].try_into() else {
        return;
    };
    let slot = i32::from_be_bytes(slot_bytes);
    let mut rest = &data[..split];
    let Ok(item) = ItemStackSerializer::read(&mut rest) else {
        return;
    };
    let item = item.to_stack();
    if super::redstone_requester::try_handle_ghost_item(player, &item, slot)
        || super::factory_panel::try_handle_ghost_item(player, &item, slot)
        || usize::try_from(slot).is_ok_and(|s| {
            crate::mods::create::redstone_link::try_handle_ghost_item(player, s, &item)
        })
    {
        return;
    }
    let Some(open) = open_category_screen(player) else {
        return;
    };
    let previous = open.proxy.get_stack(0);
    if !previous.is_empty() {
        open.taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(previous);
    }
    let known = item.is_empty()
        || open.ticker.upgrade().is_some_and(|ticker| {
            ticker
                .categories()
                .iter()
                .any(|stack| same_filter_item(stack, &item))
        })
        || open
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|stack| same_filter_item(stack, &item));
    open.proxy.set_stack(
        0,
        if known {
            item
        } else {
            ItemStack::EMPTY.clone()
        },
    );
}

/// Create's `StockTickerBlock`.
pub struct StockTickerBlock;

impl BlockMetadata for StockTickerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STOCK_TICKER])
    }
}

impl BlockBehaviour for StockTickerBlock {
    /// `getStateForPlacement`: faces towards the player, away when they sneak.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let look = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            look
        } else {
            look.opposite()
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing))],
        )
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        use_ticker(args.world, args.position, args.player, ItemStack::EMPTY)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        use_ticker(args.world, args.position, args.player, args.item_stack)
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use pumpkin_data::item::Item;
    use pumpkin_protocol::ser::NetworkWriteExt;

    use super::*;

    fn write_big_stack(buf: &mut Vec<u8>, stack: &ItemStack, count: i32) {
        ItemStackSerializer(Cow::Borrowed(stack))
            .write(buf)
            .unwrap();
        buf.put_var_int(&VarInt(count)).unwrap();
    }

    #[test]
    fn package_order_request_reads_stacks_crafts_and_address() {
        let mut buf = Vec::new();
        // ordered_stacks: 1 entry (160 iron ingots)
        buf.put_var_int(&VarInt(1)).unwrap();
        write_big_stack(&mut buf, &ItemStack::new(1, &Item::IRON_INGOT), 160);
        // ordered_crafts: 1 recipe (2 sticks + 3 diamonds, crafted 2 times)
        buf.put_var_int(&VarInt(1)).unwrap();
        buf.put_var_int(&VarInt(2)).unwrap();
        write_big_stack(&mut buf, &ItemStack::new(1, &Item::STICK), 2);
        write_big_stack(&mut buf, &ItemStack::new(1, &Item::DIAMOND), 3);
        buf.put_var_int(&VarInt(2)).unwrap();
        // address
        buf.put_var_int(&VarInt(6)).unwrap();
        buf.write_slice(b"smithy").unwrap();

        let mut reader = buf.as_slice();
        let order = read_order(&mut reader).unwrap();
        let address = read_utf8(&mut reader, MAX_ADDRESS_LEN).unwrap();
        assert!(reader.is_empty());
        assert_eq!(address, "smithy");
        assert_eq!(order.stacks.len(), 1);
        assert_eq!(
            (order.stacks[0].stack.item.id, order.stacks[0].count),
            (Item::IRON_INGOT.id, 160)
        );
        assert_eq!(order.crafts.len(), 1);
        assert_eq!(order.crafts[0].1, 2);
        assert_eq!(order.crafts[0].0.len(), 2);
    }

    #[test]
    fn overlong_address_is_rejected() {
        let mut buf = Vec::new();
        buf.put_var_int(&VarInt((MAX_ADDRESS_LEN + 1) as i32))
            .unwrap();
        let mut reader = buf.as_slice();
        assert!(read_utf8(&mut reader, MAX_ADDRESS_LEN).is_none());
    }
}
