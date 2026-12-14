//! Create's redstone requester: triggers a configured stock-network package
//! order on a rising redstone edge, with a 9-slot ghost-item screen and
//! comparator success output.
//!
//! Ported from `com.simibubi.create.content.logistics.redstoneRequester`
//! (`RedstoneRequesterBlock`, `RedstoneRequesterBlockEntity`,
//! `RedstoneRequesterMenu`, `RedstoneRequesterConfigurationPacket`,
//! `RedstoneRequesterEffectPacket`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
    SharedScreenHandler,
};
use pumpkin_inventory::slot::{NormalSlot, Slot};
use pumpkin_inventory::{Clearable, Inventory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::inventory::{self, SlotBuffer};
use super::package::BigItemStack;
use super::stock_link::{self, RequestType};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, PlacedArgs, PlayerPlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::wrench;
use crate::mods::packets::{read_block_pos, write_block_pos};
use crate::world::World;

/// `AllBlocks.REDSTONE_REQUESTER` / `AllBlockEntityTypes.REDSTONE_REQUESTER`.
pub const REDSTONE_REQUESTER: &str = "create:redstone_requester";
/// `AllMenuTypes.REDSTONE_REQUESTER`.
const REQUESTER_MENU: &str = "create:redstone_requester";
/// C2S `AllPackets.CONFIGURE_REDSTONE_REQUESTER`.
pub const CONFIGURE_REDSTONE_REQUESTER: &str = "create:configure_redstone_requester";
/// S2C `AllPackets.REDSTONE_REQUESTER_EFFECT`.
pub const REDSTONE_REQUESTER_EFFECT: &str = "create:redstone_requester_effect";
/// C2S `AllPackets.CLEAR_CONTAINER`.
pub const CLEAR_CONTAINER: &str = "create:clear_container";

const GHOST_SLOTS: usize = 9;

struct RequesterState {
    freq_id: Uuid,
    powered: bool,
    last_succeeded: bool,
    allow_partial: bool,
    address: String,
    encoded_stacks: Vec<BigItemStack>,
}

impl Default for RequesterState {
    fn default() -> Self {
        Self {
            freq_id: Uuid::new_v4(),
            powered: false,
            last_succeeded: false,
            allow_partial: false,
            address: String::new(),
            encoded_stacks: Vec::new(),
        }
    }
}

/// Create's `RedstoneRequesterBlockEntity`.
pub struct RedstoneRequesterBlockEntity {
    position: BlockPos,
    state: Mutex<RequesterState>,
}

impl RedstoneRequesterBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(RequesterState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let req = Self::new(position);
        let mut s = req
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(freq) = nbt.get_uuid("Freq") {
            s.freq_id = freq;
        }
        s.powered = nbt.get_bool("Powered").unwrap_or(false);
        s.last_succeeded = nbt.get_bool("Success").unwrap_or(false);
        s.allow_partial = nbt.get_bool("AllowPartial").unwrap_or(false);
        if let Some(addr) = nbt.get_string("EncodedAddress") {
            addr.clone_into(&mut s.address);
        }
        if let Some(enc) = nbt.get_compound("EncodedRequest") {
            s.encoded_stacks = read_order_stacks(enc);
        }
        drop(s);
        req
    }

    #[must_use]
    pub fn freq_id(&self) -> Uuid {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .freq_id
    }

    pub fn set_freq_id(&self, world: &Arc<World>, freq: Uuid) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .freq_id = freq;
        self.sync(world);
    }

    /// Configures address, partial flag and requested item counts.
    pub fn configure(
        &self,
        world: &Arc<World>,
        address: String,
        allow_partial: bool,
        amounts: &[i32],
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.address = address;
        s.allow_partial = allow_partial;
        for (entry, &amount) in s.encoded_stacks.iter_mut().zip(amounts) {
            entry.count = amount.max(1);
        }
        drop(s);
        self.sync(world);
    }

    /// Updates encoded request entries directly (also usable from tests/ghost menu).
    pub fn set_encoded_request(
        &self,
        world: &Arc<World>,
        stacks: Vec<BigItemStack>,
        address: String,
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.encoded_stacks = stacks;
        s.address = address;
        drop(s);
        self.sync(world);
    }

    /// `RedstoneRequesterBlockEntity.triggerRequest`.
    pub fn trigger_request(&self, world: &Arc<World>) -> bool {
        let (freq_id, allow_partial, address, stacks) = {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                s.freq_id,
                s.allow_partial,
                s.address.clone(),
                s.encoded_stacks.clone(),
            )
        };
        if stacks.is_empty() {
            return false;
        }
        let summary = stock_link::summary_of_network(world, freq_id);
        let mut short = false;
        for entry in &stacks {
            if summary.get_count_of(&entry.stack) < entry.count {
                short = true;
                break;
            }
        }
        if short && !allow_partial {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last_succeeded = false;
            send_requester_effect(world, self.position, false);
            self.sync(world);
            return false;
        }
        let any_sent = stock_link::broadcast_package_request(
            world,
            freq_id,
            RequestType::Redstone,
            &stacks,
            None,
            &address,
        );
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_succeeded = any_sent;
        send_requester_effect(world, self.position, any_sent);
        self.sync(world);
        world.update_neighbors(&self.position, None);
        any_sent
    }

    fn on_redstone_changed(&self, world: &Arc<World>) {
        let signal = block_receives_redstone_power(world, &self.position);
        let (was_powered, changed) = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was = s.powered;
            s.powered = signal;
            if !signal {
                s.last_succeeded = false;
            }
            (was, was != signal)
        };
        if !changed {
            return;
        }
        let (block, state) = world.get_block_and_state(&self.position);
        if block.name == REDSTONE_REQUESTER {
            let next = set_props(block, state.id, &[("powered", bool_str(signal))]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }
        if !was_powered && signal {
            let _ = self.trigger_request(world);
        } else {
            self.sync(world);
            world.update_neighbors(&self.position, None);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn open_menu(self: &Arc<Self>, player: &Player) {
        let Some(menu_id) = mods::menu_type_id(REQUESTER_MENU) else {
            return;
        };
        let ghost = Arc::new(SlotBuffer::new(GHOST_SLOTS));
        {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (idx, entry) in s.encoded_stacks.iter().take(GHOST_SLOTS).enumerate() {
                ghost.set_stack(idx, entry.stack.copy_with_count(1));
            }
        }
        let factory = RequesterScreenFactory {
            requester: Arc::downgrade(self),
            ghost,
        };
        let extra = self.position.as_long().to_be_bytes();
        let _ = player.open_modded_screen(&factory, menu_id, &extra, Some(self.position));
    }

    fn save_ghost_slots(&self, world: &Arc<World>, ghost: &SlotBuffer) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = std::mem::take(&mut s.encoded_stacks);
        let mut next = Vec::new();
        for idx in 0..GHOST_SLOTS {
            let stack = ghost.get_stack(idx);
            if stack.is_empty() {
                continue;
            }
            let count = prev
                .get(idx)
                .filter(|p| p.stack.item.id == stack.item.id)
                .map_or(1, |p| p.count.max(1));
            next.push(BigItemStack {
                stack: stack.copy_with_count(1),
                count,
            });
        }
        s.encoded_stacks = next;
        drop(s);
        self.sync(world);
    }
}

impl BlockEntity for RedstoneRequesterBlockEntity {
    fn resource_location(&self) -> &'static str {
        REDSTONE_REQUESTER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_uuid("Freq", s.freq_id);
        nbt.put_int("Power", 0);
        nbt.put_bool("Added", true);
        nbt.put_bool("Powered", s.powered);
        nbt.put_bool("Success", s.last_succeeded);
        nbt.put_bool("AllowPartial", s.allow_partial);
        nbt.put_string("EncodedAddress", s.address.clone());
        nbt.put_compound("EncodedRequest", write_order_stacks(&s.encoded_stacks));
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
}

/// Ghost slot inside `RedstoneRequesterMenu` / `FactoryPanelSetItemMenu`.
pub(in crate::mods::create) struct GhostSlot {
    inventory: Arc<dyn Inventory>,
    index: usize,
    id: AtomicU8,
}

impl GhostSlot {
    pub(in crate::mods::create) const fn new(inventory: Arc<dyn Inventory>, index: usize) -> Self {
        Self {
            inventory,
            index,
            id: AtomicU8::new(0),
        }
    }
}

impl Slot for GhostSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        Arc::clone(&self.inventory)
    }

    fn get_index(&self) -> usize {
        self.index
    }

    fn set_id(&self, id: usize) {
        self.id.store(id as u8, Ordering::Relaxed);
    }

    fn can_insert(&self, _stack: &ItemStack) -> bool {
        true
    }

    fn mark_dirty(&self) {}
}

struct RequesterScreenHandler {
    requester: Weak<RedstoneRequesterBlockEntity>,
    ghost: Arc<SlotBuffer>,
    behaviour: ScreenHandlerBehaviour,
}

impl ScreenHandler for RequesterScreenHandler {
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

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, _slot_index: i32) -> ItemStack {
        ItemStack::EMPTY.clone()
    }

    fn on_closed(&mut self, _player: &dyn InventoryPlayer) {}
}

struct RequesterScreenFactory {
    requester: Weak<RedstoneRequesterBlockEntity>,
    ghost: Arc<SlotBuffer>,
}

impl ScreenHandlerFactory for RequesterScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let mut handler = RequesterScreenHandler {
            requester: self.requester.clone(),
            ghost: Arc::clone(&self.ghost),
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
        };
        // Player inventory slots 0..35 first (matching Create's GhostItemMenu).
        for row in 0..3 {
            for col in 0..9 {
                let idx = col + row * 9 + 9;
                handler.add_slot(Arc::new(NormalSlot::new(
                    Arc::clone(player_inventory) as Arc<dyn Inventory>,
                    idx,
                )));
            }
        }
        for col in 0..9 {
            handler.add_slot(Arc::new(NormalSlot::new(
                Arc::clone(player_inventory) as Arc<dyn Inventory>,
                col,
            )));
        }
        // 9 ghost slots at 36..44.
        for idx in 0..GHOST_SLOTS {
            handler.add_slot(Arc::new(GhostSlot::new(
                Arc::clone(&self.ghost) as Arc<dyn Inventory>,
                idx,
            )));
        }
        Some(Arc::new(Mutex::new(handler)) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::text("Redstone Requester".to_owned())
    }
}

/// Handles `create:submit_ghost_item` if the player has `RedstoneRequesterMenu` open.
pub(super) fn try_handle_ghost_item(player: &Arc<Player>, item: &ItemStack, slot: i32) -> bool {
    let Ok(slot_idx) = usize::try_from(slot) else {
        return false;
    };
    if slot_idx >= GHOST_SLOTS {
        return false;
    }
    let handler_arc = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let (requester, ghost) = {
        let guard = handler_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(req_screen) = guard.as_any().downcast_ref::<RequesterScreenHandler>() else {
            return false;
        };
        req_screen
            .ghost
            .set_stack(slot_idx, item.copy_with_count(1));
        (
            req_screen.requester.upgrade(),
            Arc::clone(&req_screen.ghost),
        )
    };
    if let Some(requester) = requester {
        requester.save_ghost_slots(&player.world(), &ghost);
    }
    true
}

/// Handles `create:clear_container` (`ClearMenuPacket`) on ghost menus.
pub fn handle_clear_container(player: &Arc<Player>) {
    let handler_arc = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let req_clear = {
        let guard = handler_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_any()
            .downcast_ref::<RequesterScreenHandler>()
            .map(|req_screen| {
                req_screen.ghost.clear();
                (
                    req_screen.requester.upgrade(),
                    Arc::clone(&req_screen.ghost),
                )
            })
    };
    if let Some((Some(requester), ghost)) = req_clear {
        requester.save_ghost_slots(&player.world(), &ghost);
        return;
    }
    if super::super::redstone_link::try_clear_ghost_menu(player) {
        return;
    }
    super::factory_panel::try_clear_ghost_menu(player);
}

/// C2S `RedstoneRequesterConfigurationPacket` (`create:configure_redstone_requester`).
pub fn handle_configure(player: &Arc<Player>, data: &[u8]) {
    let Some(pos) = read_block_pos(data, 0) else {
        return;
    };
    let Some(mut rest) = data.get(8..) else {
        return;
    };
    let Ok(addr_len) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(addr_len) = usize::try_from(addr_len.0) else {
        return;
    };
    if addr_len > 256 || rest.len() < addr_len {
        return;
    }
    let Ok(address) = std::str::from_utf8(&rest[..addr_len]) else {
        return;
    };
    let address = address.to_owned();
    rest = &rest[addr_len..];
    let Some((&allow_partial_byte, after)) = rest.split_first() else {
        return;
    };
    rest = after;
    let Ok(count_var) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(count) = usize::try_from(count_var.0) else {
        return;
    };
    if count > 64 || rest.len() < count * 4 {
        return;
    }
    let mut amounts = Vec::with_capacity(count);
    for i in 0..count {
        let Ok(bytes): Result<[u8; 4], _> = rest[i * 4..i * 4 + 4].try_into() else {
            return;
        };
        amounts.push(i32::from_be_bytes(bytes));
    }
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, 20.0)
    {
        return;
    }
    if let Some(requester) = requester_at(&world, &pos) {
        requester.configure(&world, address, allow_partial_byte != 0, &amounts);
    }
}

fn send_requester_effect(world: &World, pos: BlockPos, success: bool) {
    let mut buf = Vec::with_capacity(9);
    if write_block_pos(&mut buf, pos).is_err() || buf.write_bool(success).is_err() {
        return;
    }
    let packet = CCustomPayload::new(REDSTONE_REQUESTER_EFFECT, &buf);
    world.broadcast_to_chunk(pos.chunk_position(), &packet);
}

fn write_order_stacks(stacks: &[BigItemStack]) -> NbtCompound {
    let entries: Vec<NbtTag> = stacks
        .iter()
        .map(|entry| {
            let mut c = NbtCompound::new();
            let mut stack_nbt = NbtCompound::new();
            entry.stack.write_item_stack(&mut stack_nbt);
            c.put_compound("item_stack", stack_nbt);
            c.put_int("count", entry.count);
            NbtTag::Compound(c)
        })
        .collect();
    let mut ordered = NbtCompound::new();
    ordered.put("entries", NbtTag::List(entries));
    let mut root = NbtCompound::new();
    root.put_compound("ordered_stacks", ordered);
    root.put("ordered_crafts", NbtTag::List(Vec::new()));
    root
}

fn read_order_stacks(nbt: &NbtCompound) -> Vec<BigItemStack> {
    let list = nbt
        .get_compound("ordered_stacks")
        .and_then(|o| o.get_list("entries"))
        .or_else(|| nbt.get_list("entries"))
        .unwrap_or(&[]);
    list.iter()
        .filter_map(|tag| {
            let c = tag.extract_compound()?;
            let stack = ItemStack::read_item_stack(c.get_compound("item_stack")?)?;
            let count = c.get_int("count").unwrap_or(1).max(1);
            Some(BigItemStack { stack, count })
        })
        .collect()
}

#[must_use]
pub fn requester_at(world: &World, pos: &BlockPos) -> Option<Arc<RedstoneRequesterBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `RedstoneRequesterBlock` (`create:redstone_requester`).
pub struct RedstoneRequesterBlock;

impl BlockMetadata for RedstoneRequesterBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[REDSTONE_REQUESTER])
    }
}

impl BlockBehaviour for RedstoneRequesterBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
            .clockwise_around(Axis::Y)
            .to_axis();
        let axis_str = if axis == Axis::X { "x" } else { "z" };
        let powered = block_receives_redstone_power(args.world, args.position);
        set_props(
            args.block,
            args.block.default_state.id,
            &[("axis", axis_str), ("powered", bool_str(powered))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(RedstoneRequesterBlockEntity::new(*args.position)));
        }
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        // Apply tuned `Freq` from `minecraft:block_entity_data` if held stack was tuned.
        let held = args.player.inventory.held_item();
        if let Some(freq) = super::stock_link::read_tuned_freq(&held)
            && let Some(req) = requester_at(args.world, args.position)
        {
            req.set_freq_id(args.world, freq);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(req) = requester_at(args.world, args.position) {
            req.on_redstone_changed(args.world);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(req) = requester_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if !stock_link::may_interact(req.freq_id(), args.player) {
            return BlockActionResult::Pass;
        }
        req.open_menu(args.player);
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if let Some(req) = requester_at(args.world, args.position)
            && stock_link::may_interact(req.freq_id(), args.player)
        {
            req.open_menu(args.player);
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let succeeded = requester_at(args.world, args.position).is_some_and(|r| {
            r.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last_succeeded
        });
        Some(if succeeded { 15 } else { 0 })
    }
}

/// Ensures `Block` is referenced cleanly.
const _: fn() -> &'static Block = || &Block::AIR;
const _: AtomicBool = AtomicBool::new(false);
