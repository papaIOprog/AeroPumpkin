//! Create's package postboxes (16 dyed blocks).
//!
//! Each postbox opens an 18-slot `PackagePortMenu`, accepts outgoing packages,
//! supplies arrived packages to funnels and chutes, opens its lid while viewed,
//! and links to train stations (`create:train_station`).
//!
//! Ported from `com.simibubi.create.content.logistics.packagePort.postbox`
//! (`PostboxBlock`, `PostboxBlockEntity`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::frogport::{self, PackagePortTarget};
use super::inventory::{self, ItemHandler, SlotBuffer};
use super::package;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnPlaceArgs,
    OnStateReplacedArgs, PlacedArgs, PlayerPlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, direction_name, set_props};
use crate::mods::create::wrench;
use crate::mods::packets::write_block_pos;
use crate::net::ClientPlatform;
use crate::world::World;

/// `AllBlockEntityTypes.PACKAGE_POSTBOX`.
pub const PACKAGE_POSTBOX: &str = "create:package_postbox";
/// 18-slot package port inventory size.
const PORT_SLOTS: usize = 18;

/// All 16 dyed `create:<color>_postbox` block/item IDs.
const POSTBOXES: [&str; 16] = [
    "create:white_postbox",
    "create:orange_postbox",
    "create:magenta_postbox",
    "create:light_blue_postbox",
    "create:yellow_postbox",
    "create:lime_postbox",
    "create:pink_postbox",
    "create:gray_postbox",
    "create:light_gray_postbox",
    "create:cyan_postbox",
    "create:purple_postbox",
    "create:blue_postbox",
    "create:brown_postbox",
    "create:green_postbox",
    "create:red_postbox",
    "create:black_postbox",
];

struct PostboxState {
    address_filter: String,
    accepts_packages: bool,
    target: Option<PackagePortTarget>,
}

impl Default for PostboxState {
    fn default() -> Self {
        Self {
            address_filter: String::new(),
            accepts_packages: true,
            target: None,
        }
    }
}

/// 18-slot package-only inventory that tracks open viewer count to toggle the
/// postbox's `open` blockstate (`AnimatedContainerBehaviour`).
struct PostboxInventory {
    inner: SlotBuffer,
    open_count: AtomicU32,
    dirty: AtomicBool,
}

impl PostboxInventory {
    fn new() -> Self {
        Self {
            inner: SlotBuffer::new(PORT_SLOTS),
            open_count: AtomicU32::new(0),
            dirty: AtomicBool::new(false),
        }
    }
}

impl Inventory for PostboxInventory {
    fn size(&self) -> usize {
        self.inner.size()
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        self.inner.get_stack(slot)
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        let out = self.inner.remove_stack(slot);
        self.dirty.store(true, Ordering::Relaxed);
        out
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        let out = self.inner.remove_stack_specific(slot, amount);
        self.dirty.store(true, Ordering::Relaxed);
        out
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        self.inner.set_stack(slot, stack);
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn is_valid_slot_for(&self, _slot: usize, stack: &ItemStack) -> bool {
        stack.is_empty() || package::is_package(stack)
    }

    fn on_open(&self) {
        self.open_count.fetch_add(1, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn on_close(&self) {
        let _ = self
            .open_count
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl pumpkin_inventory::Clearable for PostboxInventory {
    fn clear(&self) {
        self.inner.clear();
        self.dirty.store(true, Ordering::Relaxed);
    }
}

/// Create's `PostboxBlockEntity` (`create:package_postbox`).
pub struct PostboxBlockEntity {
    position: BlockPos,
    state: Mutex<PostboxState>,
    inventory: Arc<PostboxInventory>,
    was_open: AtomicBool,
}

impl PostboxBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(PostboxState::default()),
            inventory: Arc::new(PostboxInventory::new()),
            was_open: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let postbox = Self::new(position);
        let mut s = postbox
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(addr) = nbt.get_string("AddressFilter") {
            addr.clone_into(&mut s.address_filter);
        }
        s.accepts_packages = nbt.get_bool("AcceptsPackages").unwrap_or(true);
        if let Some(target_nbt) = nbt.get_compound("Target") {
            s.target = PackagePortTarget::read_nbt(target_nbt);
        }
        drop(s);
        if let Some(inv_nbt) = nbt.get_compound("Inventory") {
            let loaded = SlotBuffer::from_nbt(inv_nbt, PORT_SLOTS);
            for slot in 0..PORT_SLOTS {
                postbox
                    .inventory
                    .inner
                    .set_stack(slot, loaded.get_stack(slot));
            }
        }
        postbox
    }

    /// Address filter string if accepting incoming packages (`None` when disabled).
    #[must_use]
    pub fn filter_string(&self) -> Option<String> {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.accepts_packages.then(|| s.address_filter.clone())
    }

    /// Updates `AddressFilter` and `AcceptsPackages` (`PackagePortConfigurationPacket`).
    pub fn configure(&self, world: &Arc<World>, address_filter: String, accepts_packages: bool) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.address_filter = address_filter;
        s.accepts_packages = accepts_packages;
        drop(s);
        self.sync(world);
    }

    /// Sets the `create:train_station` target (`PackagePortPlacementPacket`).
    pub fn set_target(&self, world: &Arc<World>, target: PackagePortTarget) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target = Some(target);
        self.sync(world);
    }

    /// Returns the station world position this postbox is attached to, if any.
    #[must_use]
    pub fn target_station_pos(&self) -> Option<BlockPos> {
        match self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target
        {
            Some(PackagePortTarget::TrainStation { relative_pos }) => {
                Some(BlockPos(self.position.0 + relative_pos.0))
            }
            _ => None,
        }
    }

    /// Opens the shared 18-slot `create:package_port` menu.
    pub fn open_menu(&self, player: &Player) {
        frogport::open_package_port_menu(
            player,
            Arc::clone(&self.inventory) as Arc<dyn Inventory>,
            self.position,
        );
    }

    /// Direct inventory access for train station mail transfer (#120).
    #[must_use]
    pub fn take_outgoing_package(&self) -> Option<ItemStack> {
        let filter = self.filter_string();
        for slot in 0..PORT_SLOTS {
            let stack = self.inventory.get_stack(slot);
            if stack.is_empty() || !package::is_package(&stack) {
                continue;
            }
            if let Some(ref addr) = filter
                && package::match_package_address(&stack, addr)
            {
                continue;
            }
            let taken = self.inventory.remove_stack(slot);
            if !taken.is_empty() {
                return Some(taken);
            }
        }
        None
    }

    /// Inserts an arrived package from a train at the linked station (#120).
    pub fn receive_incoming_package(&self, world: &Arc<World>, stack: ItemStack) -> bool {
        let Some(filter) = self.filter_string() else {
            return false;
        };
        if !package::is_package(&stack) || !package::match_package_address(&stack, &filter) {
            return false;
        }
        for slot in 0..PORT_SLOTS {
            if self.inventory.get_stack(slot).is_empty() {
                self.inventory.set_stack(slot, stack);
                self.sync(world);
                return true;
            }
        }
        false
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn comparator_level(&self) -> u8 {
        let mut total = 0.0f32;
        for slot in 0..PORT_SLOTS {
            let s = self.inventory.get_stack(slot);
            if !s.is_empty() {
                total += f32::from(s.item_count) / f32::from(s.get_max_stack_size().max(1));
            }
        }
        if total == 0.0 {
            0
        } else {
            (1.0 + (total / PORT_SLOTS as f32) * 14.0).floor() as u8
        }
    }

    fn drop_all(&self, world: &Arc<World>) {
        let at = self.position.to_centered_f64();
        for slot in 0..PORT_SLOTS {
            let stack = self.inventory.remove_stack(slot);
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
    }
}

/// `PackagePortAutomationInventoryWrapper`: accepts outgoing (non-matching)
/// packages and extracts incoming (matching) packages.
impl ItemHandler for PostboxBlockEntity {
    fn slots(&self) -> usize {
        PORT_SLOTS
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.inventory.get_stack(slot)
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if slot >= PORT_SLOTS || !package::is_package(stack) {
            return stack.clone();
        }
        if let Some(filter) = self.filter_string()
            && package::match_package_address(stack, &filter)
        {
            return stack.clone();
        }
        if !self.inventory.get_stack(slot).is_empty() {
            return stack.clone();
        }
        if !simulate {
            self.inventory.set_stack(slot, stack.copy_with_count(1));
        }
        let rem = stack.item_count - 1;
        if rem == 0 {
            ItemStack::EMPTY.clone()
        } else {
            stack.copy_with_count(rem)
        }
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if slot >= PORT_SLOTS || amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let Some(filter) = self.filter_string() else {
            return ItemStack::EMPTY.clone();
        };
        let stack = self.inventory.get_stack(slot);
        if stack.is_empty() || !package::match_package_address(&stack, &filter) {
            return ItemStack::EMPTY.clone();
        }
        let take = amount.min(stack.item_count);
        if simulate {
            stack.copy_with_count(take)
        } else {
            self.inventory.remove_stack_specific(slot, take)
        }
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        1
    }

    fn is_item_valid(&self, _slot: usize, stack: &ItemStack) -> bool {
        package::is_package(stack)
    }
}

impl BlockEntity for PostboxBlockEntity {
    fn resource_location(&self) -> &'static str {
        PACKAGE_POSTBOX
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let open = self.inventory.open_count.load(Ordering::Relaxed) > 0;
        if self.was_open.swap(open, Ordering::Relaxed) != open {
            let (block, state) = world.get_block_and_state(&self.position);
            if block.name.ends_with("_postbox") {
                let next = set_props(block, state.id, &[("open", bool_str(open))]);
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
                world.play_sound_fine(
                    if open {
                        Sound::BlockBarrelOpen
                    } else {
                        Sound::BlockBarrelClose
                    },
                    SoundCategory::Blocks,
                    &self.position.to_centered_f64(),
                    0.5,
                    1.0,
                );
            }
        }
        if self.inventory.dirty.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_string("AddressFilter", s.address_filter.clone());
        nbt.put_bool("AcceptsPackages", s.accepts_packages);
        if let Some(ref target) = s.target {
            nbt.put_compound("Target", target.write_nbt());
        }
        drop(s);
        let mut inv = NbtCompound::new();
        self.inventory.inner.write(&mut inv);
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
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn postbox_at(world: &World, pos: &BlockPos) -> Option<Arc<PostboxBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

fn send_place_port_request(player: &Player, pos: BlockPos) {
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(frogport::S_PLACE_PACKAGE_PORT)
    {
        let mut buf = Vec::with_capacity(8);
        if write_block_pos(&mut buf, pos).is_ok() {
            let packet = CCustomPayload::new(frogport::S_PLACE_PACKAGE_PORT, &buf);
            if let Ok(bytes) = client.serialize_packet(&packet) {
                client.try_enqueue_packet(bytes);
            }
        }
    }
}

/// Create's `PostboxBlock` (all 16 dyed `create:<color>_postbox`).
pub struct PostboxBlock;

impl BlockMetadata for PostboxBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &POSTBOXES)
    }
}

impl BlockBehaviour for PostboxBlock {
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
                ("open", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PostboxBlockEntity::new(*args.position)));
        }
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        send_place_port_request(args.player, *args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(postbox) = postbox_at(args.world, args.position)
        {
            postbox.drop_all(args.world);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(postbox) = postbox_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        postbox.open_menu(args.player);
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if let Some(postbox) = postbox_at(args.world, args.position) {
            postbox.open_menu(args.player);
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(postbox_at(args.world, args.position).map_or(0, |p| p.comparator_level()))
    }
}

/// `PackagePortItem` registration for postboxes (placement trigger handled on `player_placed`).
pub struct PostboxItem;

impl ItemMetadata for PostboxItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &POSTBOXES)
    }
}

impl ItemBehaviour for PostboxItem {
    fn as_any(&self) -> &dyn Any {
        self
    }
}
