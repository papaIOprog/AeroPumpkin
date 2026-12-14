//! Create's package frogport (`create:package_frogport`), `PackagePortMenu`,
//! and `PackagePortTarget`, ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.packagePort`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::screen::WindowType;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, mods};
use pumpkin_inventory::inventory::{Clearable, Inventory, SimpleInventory};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
};
use pumpkin_inventory::slot::Slot;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CBlockUpdate, CCustomPayload};
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_world::world::BlockFlags;

use super::inventory::{self, ExtractionCountMode, Handler, ItemHandler};
use super::package;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, PathComputationType,
    UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::is_replaceable;
use crate::mods::create::kinetics::belt::{read_block_pos, write_block_pos};
use crate::mods::create::kinetics::chain_conveyor::{
    self, ChainConveyorPackage, add_pos, negate_pos, sub_pos,
};
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::packets::read_block_pos as read_wire_block_pos;
use crate::net::ClientPlatform;
use crate::world::World;

pub const PACKAGE_FROGPORT: &str = "create:package_frogport";
pub const PACKAGE_PORT_MENU: &str = "create:package_port";

/// Create's `AllPackets.PLACE_PACKAGE_PORT` (C2S).
pub const PLACE_PACKAGE_PORT: &str = "create:place_package_port";
/// Create's `AllPackets.S_PLACE_PACKAGE_PORT` (S2C).
pub const S_PLACE_PACKAGE_PORT: &str = "create:s_place_package_port";
/// Create's `AllPackets.PACKAGE_PORT_CONFIGURATION` (C2S).
pub const PACKAGE_PORT_CONFIGURATION: &str = "create:package_port_configuration";

/// `PackagePortBlockEntity` inventory size (2 rows x 9 columns).
const PORT_SLOTS: usize = 18;
/// `CLogistics.packagePortRange` default (5 blocks).
const PACKAGE_PORT_RANGE: f64 = 5.0;
/// `SmartBlockEntity.lazyTickRate` default (10 ticks).
const LAZY_TICK_RATE: i32 = 10;
/// `FrogportBlockEntity.animationProgress` step per tick (`chase(1, 0.1, LINEAR)`).
const ANIMATION_STEP: f32 = 0.1;

/// Whether `stack` places a frogport (`AllBlocks.PACKAGE_FROGPORT.isIn`).
#[must_use]
pub fn is_frogport_item(stack: &ItemStack) -> bool {
    is_item(stack, PACKAGE_FROGPORT)
}

/// `PackagePortTarget`: where a frogport sends and catches packages.
#[derive(Debug, Clone, PartialEq)]
pub enum PackagePortTarget {
    ChainConveyor {
        relative_pos: BlockPos,
        chain_pos: f32,
        connection: Option<BlockPos>,
        flipped: bool,
    },
    TrainStation {
        relative_pos: BlockPos,
    },
}

impl PackagePortTarget {
    pub(super) fn write_nbt(&self) -> NbtCompound {
        let mut tag = NbtCompound::new();
        match *self {
            Self::ChainConveyor {
                relative_pos,
                chain_pos,
                connection,
                flipped,
            } => {
                tag.put_string("type", "create:chain_conveyor".to_owned());
                write_block_pos(relative_pos, "relative_pos", &mut tag);
                tag.put_float("chain_pos", chain_pos);
                if let Some(conn) = connection {
                    write_block_pos(conn, "connection", &mut tag);
                }
                tag.put_bool("flipped", flipped);
            }
            Self::TrainStation { relative_pos } => {
                tag.put_string("type", "create:train_station".to_owned());
                write_block_pos(relative_pos, "relative_pos", &mut tag);
            }
        }
        tag
    }

    pub(super) fn read_nbt(tag: &NbtCompound) -> Option<Self> {
        let kind = tag.get_string("type")?;
        let relative_pos = read_block_pos(tag, "relative_pos")?;
        match kind {
            "create:chain_conveyor" => Some(Self::ChainConveyor {
                relative_pos,
                chain_pos: tag.get_float("chain_pos").unwrap_or(0.0),
                connection: read_block_pos(tag, "connection"),
                flipped: tag.get_bool("flipped").unwrap_or(false),
            }),
            "create:train_station" => Some(Self::TrainStation { relative_pos }),
            _ => None,
        }
    }

    fn exact_target_location(&self, world: &World, port_pos: BlockPos) -> Option<Vector3<f64>> {
        match *self {
            Self::ChainConveyor {
                relative_pos,
                chain_pos,
                connection,
                ..
            } => {
                let conveyor =
                    chain_conveyor::conveyor_at(world, &add_pos(port_pos, relative_pos))?;
                let pos = conveyor.package_position(chain_pos, connection);
                (pos.x != 0.0 || pos.y != 0.0 || pos.z != 0.0).then_some(pos)
            }
            Self::TrainStation { relative_pos } => {
                Some(add_pos(port_pos, relative_pos).to_centered_f64())
            }
        }
    }

    fn export(
        &self,
        world: &Arc<World>,
        port_pos: BlockPos,
        box_stack: &ItemStack,
        simulate: bool,
    ) -> bool {
        let Self::ChainConveyor {
            relative_pos,
            chain_pos,
            connection,
            ..
        } = *self
        else {
            return false;
        };
        let Some(conveyor) = chain_conveyor::conveyor_at(world, &add_pos(port_pos, relative_pos))
        else {
            return false;
        };
        if let Some(conn) = connection
            && !conveyor.has_connection(conn)
        {
            return false;
        }
        if simulate {
            return conveyor.speed() != 0.0 && conveyor.can_accept_packages_for(world, connection);
        }
        let pkg = ChainConveyorPackage::new(chain_pos, box_stack.clone());
        match connection {
            None => conveyor.add_looping_package(world, pkg),
            Some(conn) => conveyor.add_travelling_package(world, pkg, conn),
        }
    }
}

struct FrogportState {
    address_filter: String,
    accepts_packages: bool,
    target: Option<PackagePortTarget>,
    passive_yaw: f32,
    goggles: bool,
    failed_last_export: bool,
    send_anticipate: bool,
    open_count: i32,
    animating: bool,
    animation_progress: f32,
    currently_depositing: bool,
    animated_package: ItemStack,
}

impl Default for FrogportState {
    fn default() -> Self {
        Self {
            address_filter: String::new(),
            accepts_packages: true,
            target: None,
            passive_yaw: 0.0,
            goggles: false,
            failed_last_export: false,
            send_anticipate: false,
            open_count: 0,
            animating: false,
            animation_progress: 0.0,
            currently_depositing: false,
            animated_package: ItemStack::EMPTY.clone(),
        }
    }
}

/// 18-slot inventory wrapper that notifies the frogport when slots change and
/// tracks players opening/closing the GUI for the mouth animation.
struct FrogportInventory {
    inner: SimpleInventory,
    dirty: Arc<AtomicBool>,
    open_counter: Arc<AtomicI32>,
}

impl FrogportInventory {
    fn new(dirty: Arc<AtomicBool>, open_counter: Arc<AtomicI32>) -> Self {
        Self {
            inner: SimpleInventory::new(PORT_SLOTS),
            dirty,
            open_counter,
        }
    }
}

impl Inventory for FrogportInventory {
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
        package::is_package(stack)
    }

    fn on_open(&self) {
        self.open_counter.fetch_add(1, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn on_close(&self) {
        self.open_counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            })
            .ok();
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clearable for FrogportInventory {
    fn clear(&self) {
        self.inner.clear();
        self.dirty.store(true, Ordering::Relaxed);
    }
}

/// Slot inside `PackagePortMenu` that accepts only Create package items.
struct PackageSlot {
    inventory: Arc<dyn Inventory>,
    index: usize,
    id: AtomicU8,
}

impl PackageSlot {
    const fn new(inventory: Arc<dyn Inventory>, index: usize) -> Self {
        Self {
            inventory,
            index,
            id: AtomicU8::new(0),
        }
    }
}

impl Slot for PackageSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        Arc::clone(&self.inventory)
    }

    fn get_index(&self) -> usize {
        self.index
    }

    fn set_id(&self, id: usize) {
        self.id.store(id as u8, Ordering::Relaxed);
    }

    fn can_insert(&self, stack: &ItemStack) -> bool {
        package::is_package(stack)
    }

    fn mark_dirty(&self) {
        self.inventory.mark_dirty();
    }
}

/// Server-side screen handler for Create's `PackagePortMenu` (18 package slots
/// + 36 player inventory slots).
struct PackagePortScreenHandler {
    inventory: Arc<dyn Inventory>,
    is_spectator: bool,
    behaviour: ScreenHandlerBehaviour,
}

impl PackagePortScreenHandler {
    fn new(
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        inventory: Arc<dyn Inventory>,
        is_spectator: bool,
    ) -> Self {
        let mut handler = Self {
            inventory,
            is_spectator,
            behaviour: ScreenHandlerBehaviour::new(sync_id, Some(WindowType::Generic9x2)),
        };
        if !is_spectator {
            handler.inventory.on_open();
        }
        for slot in 0..PORT_SLOTS {
            handler.add_slot(Arc::new(PackageSlot::new(
                Arc::clone(&handler.inventory),
                slot,
            )));
        }
        let player_inv: Arc<dyn Inventory> = player_inventory.clone();
        handler.add_player_slots(&player_inv);
        handler
    }
}

impl ScreenHandler for PackagePortScreenHandler {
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
        if !self.is_spectator && !player.is_spectator() {
            self.inventory.on_close();
        }
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let slot = self.get_behaviour().slots[slot_index as usize].clone();
        if !slot.has_stack() {
            return ItemStack::EMPTY.clone();
        }
        let mut stack = slot.get_stack();
        let moved = stack.clone();
        let total_slots = self.get_behaviour().slots.len() as i32;
        if slot_index < PORT_SLOTS as i32 {
            if !self.insert_item(&mut stack, PORT_SLOTS as i32, total_slots, true) {
                return ItemStack::EMPTY.clone();
            }
        } else {
            if !package::is_package(&stack) {
                return ItemStack::EMPTY.clone();
            }
            if !self.insert_item(&mut stack, 0, PORT_SLOTS as i32, false) {
                return ItemStack::EMPTY.clone();
            }
        }
        if stack.is_empty() {
            slot.set_stack(ItemStack::EMPTY.clone());
        } else {
            slot.set_stack(stack);
        }
        moved
    }
}

struct PackagePortScreenFactory {
    inventory: Arc<dyn Inventory>,
}

impl ScreenHandlerFactory for PackagePortScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        player: &dyn InventoryPlayer,
    ) -> Option<Arc<Mutex<dyn ScreenHandler>>> {
        Some(Arc::new(Mutex::new(PackagePortScreenHandler::new(
            sync_id,
            player_inventory,
            Arc::clone(&self.inventory),
            player.is_spectator(),
        ))))
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::empty()
    }
}

/// Create's `FrogportBlockEntity`.
pub struct FrogportBlockEntity {
    position: BlockPos,
    state: Mutex<FrogportState>,
    inventory: Arc<FrogportInventory>,
    open_counter: Arc<AtomicI32>,
    changed: Arc<AtomicBool>,
    comparator_dirty: AtomicBool,
    lazy_counter: AtomicI32,
}

impl FrogportBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        let changed = Arc::new(AtomicBool::new(false));
        let open_counter = Arc::new(AtomicI32::new(0));
        let inventory = Arc::new(FrogportInventory::new(
            Arc::clone(&changed),
            Arc::clone(&open_counter),
        ));
        Self {
            position,
            state: Mutex::new(FrogportState::default()),
            inventory,
            open_counter,
            changed,
            comparator_dirty: AtomicBool::new(false),
            lazy_counter: AtomicI32::new(LAZY_TICK_RATE - 1),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let port = Self::new(position);
        if let Some(inv_nbt) = nbt.get_compound("Inventory")
            && let Some(stacks) = inventory::read_stacks(inv_nbt)
        {
            for (slot, stack) in stacks.into_iter().take(PORT_SLOTS).enumerate() {
                port.inventory.inner.set_stack(slot, stack);
            }
        }
        let mut state = port
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.target = nbt
            .get_compound("Target")
            .and_then(PackagePortTarget::read_nbt);
        nbt.get_string("AddressFilter")
            .unwrap_or("")
            .clone_into(&mut state.address_filter);
        state.accepts_packages = nbt.get_bool("AcceptsPackages").unwrap_or(false);
        state.passive_yaw = nbt.get_float("PlacedYaw").unwrap_or(0.0);
        state.failed_last_export = nbt.get_bool("FailedLastExport").unwrap_or(false);
        state.goggles = nbt.get_bool("Goggles").unwrap_or(false);
        if let Some(pkg_nbt) = nbt.get_compound("AnimatedPackage")
            && let Some(pkg) = ItemStack::read_item_stack(pkg_nbt)
            && !pkg.is_empty()
        {
            state.animated_package = pkg;
            state.currently_depositing = nbt.get_bool("Deposit").unwrap_or(false);
            state.animating = true;
            state.animation_progress = 0.0;
        }
        drop(state);
        port
    }

    fn filter_string(&self) -> Option<String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.accepts_packages.then(|| state.address_filter.clone())
    }

    fn is_animation_in_progress(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .animating
    }

    fn is_backed_up(&self) -> bool {
        (0..PORT_SLOTS).all(|slot| !self.inventory.get_stack(slot).is_empty())
    }

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        self.comparator_dirty.store(true, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `FrogportBlockEntity.write`: disk saves omit client-only `OpenCount`
    /// and never consume the one-shot `Anticipate` trigger.
    fn write_data(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(target) = &state.target {
            nbt.put_compound("Target", target.write_nbt());
        }
        nbt.put_string("AddressFilter", state.address_filter.clone());
        nbt.put_bool("AcceptsPackages", state.accepts_packages);
        if client_packet {
            nbt.put_int("OpenCount", state.open_count);
        }
        nbt.put_float("PlacedYaw", state.passive_yaw);
        if state.animating && !state.animated_package.is_empty() {
            let mut pkg_nbt = NbtCompound::new();
            state.animated_package.write_item_stack(&mut pkg_nbt);
            nbt.put_compound("AnimatedPackage", pkg_nbt);
            nbt.put_bool("Deposit", state.currently_depositing);
        }
        if client_packet && state.send_anticipate {
            state.send_anticipate = false;
            nbt.put_bool("Anticipate", true);
        }
        if state.failed_last_export {
            nbt.put_bool("FailedLastExport", true);
        }
        if state.goggles {
            nbt.put_bool("Goggles", true);
        }
        drop(state);

        let stacks: Vec<ItemStack> = (0..PORT_SLOTS)
            .map(|slot| self.inventory.get_stack(slot))
            .collect();
        let mut inv_nbt = NbtCompound::new();
        inventory::write_stacks(&stacks, &mut inv_nbt);
        nbt.put_compound("Inventory", inv_nbt);
    }

    /// `FrogportBlockEntity.sendAnticipate`.
    pub(in crate::mods::create) fn send_anticipate(&self, world: &Arc<World>) {
        if self.is_animation_in_progress() || self.is_backed_up() {
            return;
        }
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send_anticipate = true;
        self.sync(world);
    }

    /// `FrogportBlockEntity.startAnimation`.
    pub(in crate::mods::create) fn start_animation(
        &self,
        world: &Arc<World>,
        box_stack: ItemStack,
        deposit: bool,
    ) {
        if !package::is_package(&box_stack) {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if deposit && state.target.is_none() {
            return;
        }
        state.animating = true;
        state.animation_progress = 0.0;
        state.animated_package = box_stack;
        state.currently_depositing = deposit;
        drop(state);
        self.sync(world);
    }

    /// `ChainConveyorFrogportTarget.register`: registers this port on its
    /// target chain conveyor, jumping to the opposite conveyor if reversed.
    fn register_with_target(&self, world: &Arc<World>) {
        let (target, filter) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.target.clone(),
                state.accepts_packages.then(|| state.address_filter.clone()),
            )
        };
        let Some(PackagePortTarget::ChainConveyor {
            mut relative_pos,
            mut chain_pos,
            mut connection,
            mut flipped,
        }) = target
        else {
            return;
        };
        let Some(conveyor) =
            chain_conveyor::conveyor_at(world, &add_pos(self.position, relative_pos))
        else {
            return;
        };
        let mut actual_conveyor = conveyor;
        if let Some(conn) = connection
            && (actual_conveyor.speed() < 0.0) != flipped
            && actual_conveyor.speed() != 0.0
        {
            actual_conveyor.deregister_port(negate_pos(relative_pos), filter.as_deref());
            let other_pos = add_pos(add_pos(self.position, relative_pos), conn);
            let Some(other) = chain_conveyor::conveyor_at(world, &other_pos) else {
                return;
            };
            if let Some(stats) = actual_conveyor.connection_stats(conn) {
                chain_pos = (stats.chain_length - chain_pos).max(0.0);
            }
            connection = Some(negate_pos(conn));
            flipped = !flipped;
            relative_pos = sub_pos(other_pos, self.position);
            actual_conveyor = other;
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .target = Some(PackagePortTarget::ChainConveyor {
                relative_pos,
                chain_pos,
                connection,
                flipped,
            });
            self.sync(world);
        }
        let Some(filter) = filter else {
            return;
        };
        actual_conveyor.register_port(negate_pos(relative_pos), chain_pos, connection, &filter);
    }

    fn deregister_from_target(&self, world: &World, prev_filter: Option<&str>) {
        let target = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target
            .clone();
        if let Some(PackagePortTarget::ChainConveyor { relative_pos, .. }) = target
            && let Some(conveyor) =
                chain_conveyor::conveyor_at(world, &add_pos(self.position, relative_pos))
        {
            conveyor.deregister_port(negate_pos(relative_pos), prev_filter);
        }
    }

    /// `tryPushingToAdjacentInventories`: pushes matching packages down into
    /// the inventory or packager directly below.
    fn try_pushing_below(&self, world: &Arc<World>) {
        let mut failed = false;
        let below = self.position.down();
        if frogport_at(world, &below).is_some() {
            return;
        }
        let Some(handler) = inventory::handler_at(world, &below) else {
            return;
        };
        let filter = self.filter_string();
        for slot in 0..PORT_SLOTS {
            let stack = self.inventory.get_stack(slot);
            if stack.is_empty() || !package::is_package(&stack) {
                continue;
            }
            // Only export arrived packages (matching our filter) via `itemHandler`.
            let Some(ref filter_str) = filter else {
                continue;
            };
            if !package::match_package_address(&stack, filter_str) {
                continue;
            }
            let one = stack.copy_with_count(1);
            let remainder = inventory::insert_stacked(handler.as_ref(), &one, false);
            if remainder.is_empty() {
                self.inventory.remove_stack_specific(slot, 1);
                self.changed.store(true, Ordering::Relaxed);
            } else {
                failed = true;
            }
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.failed_last_export != failed {
            state.failed_last_export = failed;
            self.changed.store(true, Ordering::Relaxed);
        }
    }

    /// `tryPullingFromOwnAndAdjacentInventories`: pulls an outgoing package
    /// from our own 18 slots or the inventory/packager below and launches it.
    pub(in crate::mods::create) fn try_pulling_outgoing(&self, world: &Arc<World>) {
        if self.is_animation_in_progress() {
            return;
        }
        let target = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target
            .clone();
        let Some(target) = target else {
            return;
        };
        let probe = package::default_box();
        if !target.export(world, self.position, &probe, true) {
            return;
        }
        let own_handler: Handler = Arc::new(inventory::Container(
            Arc::clone(&self.inventory) as Arc<dyn Inventory>
        ));
        if self.try_pulling_from(world, own_handler.as_ref(), false) {
            return;
        }
        let below = self.position.down();
        if frogport_at(world, &below).is_some() {
            return;
        }
        if let Some(below_handler) = inventory::handler_at(world, &below) {
            let is_packager = world.get_block(&below).name == "create:packager";
            let _ = self.try_pulling_from(world, below_handler.as_ref(), is_packager);
        }
    }

    fn try_pulling_from(
        &self,
        world: &Arc<World>,
        handler: &dyn ItemHandler,
        is_packager: bool,
    ) -> bool {
        let filter = self.filter_string();
        let extracted = inventory::extract(
            handler,
            |stack| {
                if !package::is_package(stack) {
                    return false;
                }
                let Some(ref filter_str) = filter else {
                    return true;
                };
                is_packager || !package::match_package_address(stack, filter_str)
            },
            ExtractionCountMode::UpTo,
            1,
            false,
        );
        if extracted.is_empty() {
            return false;
        }
        self.start_animation(world, extracted, true);
        true
    }

    fn open_menu(&self, player: &Player) {
        open_package_port_menu(
            player,
            Arc::clone(&self.inventory) as Arc<dyn Inventory>,
            self.position,
        );
    }
}

/// Opens the shared 18-slot `create:package_port` menu for a frogport or postbox.
pub(super) fn open_package_port_menu(
    player: &Player,
    inventory: Arc<dyn Inventory>,
    position: BlockPos,
) {
    let Some(menu_id) = mods::menu_type_id(PACKAGE_PORT_MENU) else {
        return;
    };
    let factory = PackagePortScreenFactory { inventory };
    let extra = position.as_long().to_be_bytes();
    let _ = player.open_modded_screen(&factory, menu_id, &extra, Some(position));
}

/// `PackagePortAutomationInventoryWrapper`: funnels, chutes, and arms insert
/// outgoing (non-matching) packages and extract arrived (matching) packages.
impl ItemHandler for FrogportBlockEntity {
    fn slots(&self) -> usize {
        PORT_SLOTS
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.inventory.get_stack(slot)
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if !package::is_package(stack) {
            return stack.clone();
        }
        if let Some(filter) = self.filter_string()
            && package::match_package_address(stack, &filter)
        {
            return stack.clone();
        }
        let in_slot = self.inventory.get_stack(slot);
        if !in_slot.is_empty() {
            return stack.clone();
        }
        if !simulate {
            self.inventory.set_stack(slot, stack.copy_with_count(1));
        }
        stack.copy_with_count(stack.item_count - 1)
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        let preview = self.inventory.get_stack(slot);
        if !package::is_package(&preview) || amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let Some(filter) = self.filter_string() else {
            return ItemStack::EMPTY.clone();
        };
        if !package::match_package_address(&preview, &filter) {
            return ItemStack::EMPTY.clone();
        }
        let take = amount.min(preview.item_count);
        if simulate {
            preview.copy_with_count(take)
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

impl BlockEntity for FrogportBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        // Sync OpenCount changes from menu open/close.
        let open_now = self.open_counter.load(Ordering::Relaxed);
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.open_count != open_now {
                state.open_count = open_now;
                self.changed.store(true, Ordering::Relaxed);
            }
        }

        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }

        // Lazy tick (every 10 ticks): register with chain conveyor, push/pull packages.
        let do_lazy = {
            let next = self.lazy_counter.fetch_add(1, Ordering::Relaxed) + 1;
            if next >= LAZY_TICK_RATE {
                self.lazy_counter.store(0, Ordering::Relaxed);
                true
            } else {
                false
            }
        };
        if do_lazy {
            self.register_with_target(world);
            if !self.is_animation_in_progress() {
                self.try_pushing_below(world);
                self.try_pulling_outgoing(world);
            }
        }

        // Advance tongue animation if active.
        let mut launch: Option<(Option<PackagePortTarget>, ItemStack)> = None;
        let mut arrived: Option<ItemStack> = None;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.animating {
                return;
            }
            state.animation_progress = (state.animation_progress + ANIMATION_STEP).min(1.0);
            let value = state.animation_progress;
            if state.currently_depositing && value > 0.5 && !state.animated_package.is_empty() {
                let pkg = std::mem::replace(&mut state.animated_package, ItemStack::EMPTY.clone());
                launch = Some((state.target.clone(), pkg));
            }
            if value >= 1.0 {
                state.animating = false;
                state.animation_progress = 0.0;
                if !state.currently_depositing && !state.animated_package.is_empty() {
                    arrived = Some(std::mem::replace(
                        &mut state.animated_package,
                        ItemStack::EMPTY.clone(),
                    ));
                } else {
                    state.animated_package = ItemStack::EMPTY.clone();
                }
            }
        }

        if let Some((target, pkg)) = launch {
            let exported = target.is_some_and(|t| t.export(world, self.position, &pkg, false));
            if !exported {
                world.drop_stack_at(self.position.to_centered_f64(), Vector3::default(), pkg);
            }
        }

        if let Some(pkg) = arrived {
            let mut placed = false;
            for slot in 0..PORT_SLOTS {
                if self.inventory.get_stack(slot).is_empty() {
                    self.inventory.set_stack(slot, pkg.clone());
                    placed = true;
                    break;
                }
            }
            if !placed {
                world.drop_stack_at(self.position.to_centered_f64(), Vector3::default(), pkg);
            }
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        PACKAGE_FROGPORT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_data(&mut nbt, true);
        Some(nbt)
    }

    fn is_comparator_dirty(&self) -> bool {
        self.comparator_dirty.load(Ordering::Relaxed)
    }

    fn clear_comparator_dirty(&self) {
        self.comparator_dirty.store(false, Ordering::Relaxed);
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let filter = self.filter_string();
        self.deregister_from_target(world, filter.as_deref());
        let at = position.to_centered_f64();
        for slot in 0..PORT_SLOTS {
            let stack = self.inventory.remove_stack(slot);
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The frogport block entity at `position`.
#[must_use]
pub fn frogport_at(world: &World, position: &BlockPos) -> Option<Arc<FrogportBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// Called by `ChainConveyorBlockEntity` when a matching package approaches.
pub(in crate::mods::create) fn notify_anticipate(world: &Arc<World>, position: &BlockPos) {
    if let Some(port) = frogport_at(world, position) {
        port.send_anticipate(world);
    }
}

/// Called by `ChainConveyorBlockEntity` when a matching package arrives at a
/// frogport's chain position. Returns true if the frogport caught it.
#[must_use]
pub(in crate::mods::create) fn export_from_chain(
    world: &Arc<World>,
    position: &BlockPos,
    item: ItemStack,
) -> bool {
    let Some(port) = frogport_at(world, position) else {
        return false;
    };
    if port.is_animation_in_progress() || port.is_backed_up() {
        return false;
    }
    port.start_animation(world, item, false);
    true
}

/// Called by `PackagerBlockEntity::wake_the_frogs` when a package finishes
/// packing so a frogport on top grabs it without waiting for `lazyTick`.
pub(in crate::mods::create) fn wake_frogport_above(world: &Arc<World>, packager_pos: &BlockPos) {
    if let Some(port) = frogport_at(world, &packager_pos.up()) {
        port.try_pulling_outgoing(world);
    }
}

/// Decodes `PackagePortPlacementPacket` (`create:place_package_port`).
#[must_use]
pub fn decode_place_port(data: &[u8]) -> Option<(PackagePortTarget, BlockPos)> {
    let mut rest = data;
    let type_id = VarInt::decode(&mut rest).ok()?.0;
    let target = match type_id {
        0 => {
            let relative_pos = read_wire_block_pos(rest, 0)?;
            rest = rest.get(8..)?;
            let chain_pos = f32::from_be_bytes(rest.get(0..4)?.try_into().ok()?);
            rest = rest.get(4..)?;
            let (&has_conn, after) = rest.split_first()?;
            rest = after;
            let connection = if has_conn != 0 {
                let c = read_wire_block_pos(rest, 0)?;
                rest = rest.get(8..)?;
                Some(c)
            } else {
                None
            };
            let (&flipped, after) = rest.split_first()?;
            rest = after;
            PackagePortTarget::ChainConveyor {
                relative_pos,
                chain_pos,
                connection,
                flipped: flipped != 0,
            }
        }
        1 => {
            let relative_pos = read_wire_block_pos(rest, 0)?;
            rest = rest.get(8..)?;
            PackagePortTarget::TrainStation { relative_pos }
        }
        _ => return None,
    };
    let pos = read_wire_block_pos(rest, 0)?;
    Some((target, pos))
}

/// `PackagePortPlacementPacket.handle`: binds a newly placed frogport to its
/// target chain conveyor and opens its configuration GUI.
pub fn handle_place_port(player: &Arc<Player>, data: &[u8]) {
    let Some((mut target, pos)) = decode_place_port(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, 20.0)
    {
        return;
    }
    if let Some(postbox) = super::postbox::postbox_at(&world, &pos) {
        if matches!(target, PackagePortTarget::TrainStation { .. }) {
            postbox.set_target(&world, target);
            postbox.open_menu(player);
        }
        return;
    }
    let Some(port) = frogport_at(&world, &pos) else {
        return;
    };
    let Some(target_loc) = target.exact_target_location(&world, pos) else {
        return;
    };
    let PackagePortTarget::ChainConveyor {
        relative_pos,
        ref mut flipped,
        ..
    } = target
    else {
        return;
    };
    let port_base = Vector3::new(
        f64::from(pos.0.x) + 0.5,
        f64::from(pos.0.y),
        f64::from(pos.0.z) + 0.5,
    );
    let dx = target_loc.x - port_base.x;
    let dy = target_loc.y - port_base.y;
    let dz = target_loc.z - port_base.z;
    let max_dist = PACKAGE_PORT_RANGE + 2.0;
    if dx * dx + dy * dy + dz * dz > max_dist * max_dist {
        return;
    }
    if let Some(conveyor) = chain_conveyor::conveyor_at(&world, &add_pos(pos, relative_pos)) {
        *flipped = conveyor.speed() < 0.0;
    }
    port.state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .target = Some(target);
    port.register_with_target(&world);
    port.sync(&world);
    port.open_menu(player);
}

/// Decodes `PackagePortConfigurationPacket` (`create:package_port_configuration`).
#[must_use]
pub fn decode_config_packet(data: &[u8]) -> Option<(BlockPos, String, bool)> {
    let pos = read_wire_block_pos(data, 0)?;
    let mut rest = data.get(8..)?;
    let raw_len = VarInt::decode(&mut rest).ok()?.0;
    let len = usize::try_from(raw_len).ok()?;
    if len > 256 {
        return None;
    }
    let bytes = rest.get(..len)?;
    let filter = std::str::from_utf8(bytes).ok()?.to_owned();
    let accept = *rest.get(len)? != 0;
    Some((pos, filter, accept))
}

/// `PackagePortConfigurationPacket.applySettings`.
pub fn handle_config_packet(player: &Arc<Player>, data: &[u8]) {
    let Some((pos, new_filter, accept_packages)) = decode_config_packet(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, 20.0)
    {
        return;
    }
    if let Some(postbox) = super::postbox::postbox_at(&world, &pos) {
        postbox.configure(&world, new_filter, accept_packages);
        return;
    }
    let Some(port) = frogport_at(&world, &pos) else {
        return;
    };
    let prev_filter = port.filter_string();
    let changed = {
        let mut state = port
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.address_filter == new_filter && state.accepts_packages == accept_packages {
            false
        } else {
            state.address_filter = new_filter;
            state.accepts_packages = accept_packages;
            true
        }
    };
    if !changed {
        return;
    }
    port.deregister_from_target(&world, prev_filter.as_deref());
    port.register_with_target(&world);
    port.sync(&world);
}

fn send_place_port_request(player: &Player, pos: BlockPos) {
    let body = pos.as_long().to_be_bytes();
    let packet = CCustomPayload::new(S_PLACE_PACKAGE_PORT, &body);
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(S_PLACE_PACKAGE_PORT)
        && let Ok(bytes) = client.serialize_packet(&packet)
    {
        client.try_enqueue_packet(bytes);
    }
}

/// Create's `PackagePortItem` for `create:package_frogport`: sets `PlacedYaw`
/// and sends `create:s_place_package_port` to the placing client so it flushes
/// its selected chain conveyor target.
pub struct FrogportItem;

impl ItemMetadata for FrogportItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[PACKAGE_FROGPORT])
    }
}

impl ItemBehaviour for FrogportItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        clicked_block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() {
            return BlockActionResult::Fail;
        }
        if clicked_block.name == chain_conveyor::CHAIN_CONVEYOR {
            return BlockActionResult::Success;
        }
        let world = player.world();
        let target_pos = if is_replaceable(&world, &location) {
            location
        } else {
            location.offset(face.to_offset())
        };
        if !world.is_in_build_limit(target_pos)
            || world.is_in_spawn_protection(player, &target_pos)
            || !is_replaceable(&world, &target_pos)
        {
            return BlockActionResult::Fail;
        }
        let Some(block) = Block::from_item_id(item.item.id) else {
            return BlockActionResult::Pass;
        };
        let state_id = block.default_state.id;
        for shape in BlockState::from_id(state_id).get_block_collision_shapes_at(&target_pos) {
            if !world
                .get_entities_at_box(&shape.at_pos(target_pos))
                .is_empty()
            {
                return BlockActionResult::Fail;
            }
        }
        world.set_block_state(&target_pos, state_id, BlockFlags::NOTIFY_ALL);
        // Send the block update immediately so the client has the block and BE
        // before `create:s_place_package_port` triggers the target flush.
        player.try_send_client_packet(&CBlockUpdate::new(
            target_pos,
            VarInt(i32::from(state_id.as_u16())),
        ));
        if let Some(port) = frogport_at(&world, &target_pos) {
            let center = target_pos.to_centered_f64();
            let p = player.get_entity().pos.load();
            let raw_yaw = ((center.x - p.x).atan2(center.z - p.z).to_degrees()) as f32;
            let snapped = (raw_yaw / 11.25).round() * 11.25;
            port.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .passive_yaw = snapped;
            port.sync(&world);
        }
        world.play_sound_fine(
            Sound::BlockNetheriteBlockPlace,
            SoundCategory::Blocks,
            &target_pos.to_centered_f64(),
            1.0,
            0.8,
        );
        if player.gamemode.load() != GameMode::Creative {
            item.decrement(1);
        }
        send_place_port_request(player, target_pos);
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn frogport_comparator(world: &World, position: &BlockPos) -> u8 {
    let Some(port) = frogport_at(world, position) else {
        return 0;
    };
    let mut fill = 0.0f64;
    let mut any = false;
    for slot in 0..PORT_SLOTS {
        let stack = port.inventory.get_stack(slot);
        if stack.is_empty() {
            continue;
        }
        any = true;
        fill += f64::from(stack.item_count) / f64::from(stack.get_max_stack_size().max(1));
    }
    let avg = fill / PORT_SLOTS as f64;
    (avg * 14.0).floor().clamp(0.0, 14.0) as u8 + u8::from(any)
}

/// Create's `FrogportBlock`.
pub struct FrogportBlock;

impl BlockMetadata for FrogportBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PACKAGE_FROGPORT])
    }
}

impl BlockBehaviour for FrogportBlock {
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(port) = frogport_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        port.open_menu(args.player);
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(port) = frogport_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if is_item(args.item_stack, "create:goggles") {
            let equipped = {
                let mut state = port
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.goggles {
                    false
                } else {
                    state.goggles = true;
                    true
                }
            };
            if equipped {
                port.sync(args.world);
                args.world.play_sound_fine(
                    Sound::ItemArmorEquipGold,
                    SoundCategory::Blocks,
                    &args.position.to_centered_f64(),
                    0.5,
                    1.0,
                );
                return BlockActionResult::Success;
            }
        }
        port.open_menu(args.player);
        BlockActionResult::Success
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(frogport_comparator(args.world, args.position))
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_protocol::ser::NetworkWriteExt;

    use super::*;

    #[test]
    fn place_port_packet_decodes_chain_target_with_and_without_connection() {
        let rel = BlockPos::new(0, 3, -1);
        let conn = BlockPos::new(10, 0, 0);
        let pos = BlockPos::new(-50, 141, -300);

        let mut bytes = Vec::new();
        bytes.write_var_int(&VarInt(0)).unwrap();
        bytes.extend_from_slice(&rel.as_long().to_be_bytes());
        bytes.extend_from_slice(&4.25f32.to_be_bytes());
        bytes.push(1);
        bytes.extend_from_slice(&conn.as_long().to_be_bytes());
        bytes.push(1);
        bytes.extend_from_slice(&pos.as_long().to_be_bytes());

        let (target, decoded_pos) = decode_place_port(&bytes).expect("valid placement");
        assert_eq!(decoded_pos, pos);
        assert_eq!(
            target,
            PackagePortTarget::ChainConveyor {
                relative_pos: rel,
                chain_pos: 4.25,
                connection: Some(conn),
                flipped: true,
            }
        );

        let mut nbt = target.write_nbt();
        assert_eq!(PackagePortTarget::read_nbt(&nbt), Some(target));
        nbt.put_string("type", "unknown:type".to_owned());
        assert!(PackagePortTarget::read_nbt(&nbt).is_none());
    }

    #[test]
    fn config_packet_decodes_address_and_accept_flag() {
        let pos = BlockPos::new(12, 70, -44);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&pos.as_long().to_be_bytes());
        bytes.write_var_int(&VarInt(6)).unwrap();
        bytes.extend_from_slice(b"base-*");
        bytes.push(0);

        let decoded = decode_config_packet(&bytes).expect("valid config");
        assert_eq!(decoded, (pos, "base-*".to_owned(), false));
    }
}
