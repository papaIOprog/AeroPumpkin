//! How a machine moves stacks in and out of an inventory.
//!
//! That is `NeoForge`'s `IItemHandler` over Pumpkin's inventories and
//! Create's own, `ItemHandlerHelper.insertItemStacked`, Create's
//! `ItemHelper.extract` and its `VersionedInventoryTrackerBehaviour`. `C:` is
//! `com.simibubi.create.foundation` and `com.simibubi.create.content.logistics`.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_inventory::inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use rustc_hash::FxHasher;

use super::chute::ChuteBlockEntity;
use super::depot::DepotBlockEntity;
use super::frogport::FrogportBlockEntity;
use super::packager::PackagerBlockEntity;
use super::storage::CreativeCrateBlockEntity;
use super::vault::ItemVaultBlockEntity;
use crate::block::entities::BlockEntity;
use crate::mods::create::kinetics::belt;
use crate::world::World;

/// `IItemHandler`: the slots of an inventory, as a machine sees them.
pub trait ItemHandler: Send + Sync {
    fn slots(&self) -> usize;

    fn stack_in_slot(&self, slot: usize) -> ItemStack;

    /// `insertItem`: what of `stack` did not fit into `slot`.
    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack;

    /// `extractItem`: what was taken out of `slot`, at most `amount`.
    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack;

    fn slot_limit(&self, slot: usize) -> u8;

    fn is_item_valid(&self, slot: usize, stack: &ItemStack) -> bool;
}

/// `ItemStackHandler`: a plain list of slots an `ItemHandler` works on, as
/// Create collects a package's contents into.
#[derive(Default)]
pub struct SlotBuffer {
    stacks: Mutex<Vec<ItemStack>>,
}

impl SlotBuffer {
    #[must_use]
    pub fn new(size: usize) -> Self {
        Self {
            stacks: Mutex::new(vec![ItemStack::EMPTY.clone(); size]),
        }
    }

    /// `deserializeNBT`: the stacks of `nbt`, `Size` and all, in a handler
    /// of `size` slots.
    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound, size: usize) -> Self {
        let mut stacks = read_stacks(nbt).unwrap_or_default();
        stacks.resize(size, ItemStack::EMPTY.clone());
        Self {
            stacks: Mutex::new(stacks),
        }
    }

    /// `serializeNBT`.
    pub fn write(&self, nbt: &mut NbtCompound) {
        let stacks = self
            .stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_stacks(&stacks, nbt);
    }

    /// `setStackInSlot`.
    pub fn set_stack(&self, slot: usize, stack: ItemStack) {
        let mut stacks = self
            .stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = stacks.get_mut(slot) {
            *entry = stack;
        }
    }

    /// The slots' contents, in order.
    #[must_use]
    pub fn stacks(&self) -> Vec<ItemStack> {
        self.stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl ItemHandler for SlotBuffer {
    fn slots(&self) -> usize {
        self.stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        let mut stacks = self
            .stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        insert_into_slot(&mut stacks, slot, stack, simulate)
    }

    /// `ItemStackHandler.extractItem`: at most a stack's worth.
    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        let mut stacks = self
            .stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        extract_from_slot(&mut stacks, slot, amount, simulate)
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl Inventory for SlotBuffer {
    fn size(&self) -> usize {
        self.slots()
    }

    fn is_empty(&self) -> bool {
        self.stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(ItemStack::is_empty)
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        self.stack_in_slot(slot)
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        let mut stacks = self
            .stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stacks.get_mut(slot).map_or_else(
            || ItemStack::EMPTY.clone(),
            |entry| std::mem::replace(entry, ItemStack::EMPTY.clone()),
        )
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        self.extract(slot, amount, false)
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        Self::set_stack(self, slot, stack);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl pumpkin_inventory::Clearable for SlotBuffer {
    fn clear(&self) {
        let mut stacks = self
            .stacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in stacks.iter_mut() {
            *slot = ItemStack::EMPTY.clone();
        }
    }
}

/// `InvWrapper`: a container's inventory, every slot from every side, as
/// Pumpkin's hoppers see it too.
pub struct Container(pub Arc<dyn Inventory>);

impl ItemHandler for Container {
    fn slots(&self) -> usize {
        self.0.size()
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.0.get_stack(slot)
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if stack.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let in_slot = self.0.get_stack(slot);
        let limit = self
            .0
            .get_max_count_per_stack()
            .min(stack.get_max_stack_size());
        let accepted = if in_slot.is_empty() {
            if !self.0.is_valid_slot_for(slot, stack) {
                return stack.clone();
            }
            limit
        } else if in_slot.are_items_and_components_equal(stack) {
            limit.saturating_sub(in_slot.item_count)
        } else {
            return stack.clone();
        }
        .min(stack.item_count);
        if !simulate {
            if in_slot.is_empty() {
                self.0.set_stack(slot, stack.copy_with_count(accepted));
            } else {
                let mut grown = in_slot;
                grown.increment(accepted);
                self.0.set_stack(slot, grown);
            }
            self.0.mark_dirty();
        }
        stack.copy_with_count(stack.item_count - accepted)
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        let in_slot = self.0.get_stack(slot);
        if in_slot.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        // No more than the slot holds: a simulation promises what the real one takes.
        let taken = amount
            .min(in_slot.item_count)
            .min(self.0.get_max_count_per_stack());
        if simulate {
            return in_slot.copy_with_count(taken);
        }
        let taken = self.0.remove_stack_specific(slot, taken);
        if !taken.is_empty() {
            self.0.mark_dirty();
        }
        taken
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        self.0.get_max_count_per_stack()
    }

    fn is_item_valid(&self, slot: usize, stack: &ItemStack) -> bool {
        self.0.is_valid_slot_for(slot, stack)
    }
}

/// A block entity as the block's own type, if it is one.
#[must_use]
pub fn downcast_block_entity<T: BlockEntity>(entity: &Arc<dyn BlockEntity>) -> Option<Arc<T>> {
    let entity: Arc<dyn BlockEntity> = Arc::clone(entity);
    Arc::downcast::<T>(entity).ok()
}

/// `Capabilities.ItemHandler.BLOCK` of a block: what its neighbours move
/// stacks with.
pub type Handler = Arc<dyn ItemHandler>;

/// The handler at `position`, if the block there has an inventory: a
/// container's, a depot's, a chute's, a vault's or a creative crate's.
#[must_use]
pub fn handler_at(world: &Arc<World>, position: &BlockPos) -> Option<Handler> {
    let entity = world.get_block_entity(position)?;
    if let Some(connector) = downcast_block_entity::<
        crate::mods::simulated::docking_connector::DockingConnectorBlockEntity,
    >(&entity)
    {
        return Some(connector.item_handler(world));
    }
    if let Some(depot) = downcast_block_entity::<DepotBlockEntity>(&entity) {
        return Some(depot);
    }
    if let Some(chute) = downcast_block_entity::<ChuteBlockEntity>(&entity) {
        return Some(chute);
    }
    if let Some(vault) = downcast_block_entity::<ItemVaultBlockEntity>(&entity) {
        return vault.combined_handler(world);
    }
    if let Some(crate_be) = downcast_block_entity::<CreativeCrateBlockEntity>(&entity) {
        return Some(crate_be);
    }
    if let Some(port) = downcast_block_entity::<FrogportBlockEntity>(&entity) {
        return Some(port);
    }
    if let Some(packager) = downcast_block_entity::<PackagerBlockEntity>(&entity) {
        return Some(packager.item_handler(world));
    }
    if let Some(millstone) = downcast_block_entity::<
        crate::mods::create::kinetics::machines::millstone::MillstoneBlockEntity,
    >(&entity)
    {
        return Some(millstone);
    }
    if let Some(basin) = downcast_block_entity::<
        crate::mods::create::kinetics::machines::basin::BasinBlockEntity,
    >(&entity)
    {
        return Some(basin);
    }
    if let Some(deployer) = downcast_block_entity::<
        crate::mods::create::kinetics::machines::deployer::DeployerBlockEntity,
    >(&entity)
    {
        return Some(deployer);
    }
    if let Some(crafter) = downcast_block_entity::<
        crate::mods::create::kinetics::machines::crafter::CrafterBlockEntity,
    >(&entity)
    {
        return Some(crafter.item_handler(world));
    }
    if let Some(psi) = downcast_block_entity::<
        crate::mods::create::contraption::psi::PortableItemInterfaceBlockEntity,
    >(&entity)
    {
        return Some(psi.item_handler(world));
    }
    if let Some(ejector) = downcast_block_entity::<super::ejector::EjectorBlockEntity>(&entity) {
        return Some(ejector);
    }
    if let Some(tunnel) = downcast_block_entity::<super::tunnel::TunnelBlockEntity>(&entity) {
        return Some(tunnel);
    }
    if let Some(postbox) = downcast_block_entity::<super::postbox::PostboxBlockEntity>(&entity) {
        return Some(postbox);
    }
    if let Some(drain) = downcast_block_entity::<
        crate::mods::create::fluids::processing::ItemDrainBlockEntity,
    >(&entity)
    {
        return Some(drain);
    }
    if let Some(belt_handler) = belt::segment_handler(world, position) {
        return Some(belt_handler);
    }
    // Simulated's auger shaft: its slot, to a side; a cogwheel auger keeps
    // its slot to itself.
    if let Some(auger) =
        downcast_block_entity::<crate::mods::simulated::auger::AugerShaftBlockEntity>(&entity)
    {
        return auger.item_handler(world);
    }
    Arc::clone(&entity)
        .get_inventory()
        .map(|inventory| Arc::new(Container(inventory)) as Handler)
}

/// Whether the block at `position` exposes an item handler (excluding packagers
/// when callers check separately), without needing an `Arc<World>`.
#[must_use]
pub fn has_handler_at(world: &World, position: &BlockPos) -> bool {
    let Some(entity) = world.get_block_entity(position) else {
        return false;
    };
    downcast_block_entity::<DepotBlockEntity>(&entity).is_some()
        || downcast_block_entity::<ChuteBlockEntity>(&entity).is_some()
        || downcast_block_entity::<ItemVaultBlockEntity>(&entity).is_some()
        || downcast_block_entity::<CreativeCrateBlockEntity>(&entity).is_some()
        || downcast_block_entity::<FrogportBlockEntity>(&entity).is_some()
        || downcast_block_entity::<PackagerBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::create::kinetics::machines::millstone::MillstoneBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::create::kinetics::machines::basin::BasinBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::create::kinetics::machines::deployer::DeployerBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::create::kinetics::machines::crafter::CrafterBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::create::contraption::psi::PortableItemInterfaceBlockEntity>(&entity).is_some()
        || downcast_block_entity::<super::ejector::EjectorBlockEntity>(&entity).is_some()
        || downcast_block_entity::<super::tunnel::TunnelBlockEntity>(&entity).is_some()
        || downcast_block_entity::<super::postbox::PostboxBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::create::fluids::processing::ItemDrainBlockEntity>(&entity).is_some()
        || downcast_block_entity::<crate::mods::simulated::auger::AugerShaftBlockEntity>(&entity).is_some()
        || entity.get_inventory().is_some()
}

/// What `InventoryIdentifier.get` tells apart: which inventory a block holds.
/// Two packagers on the same container or item vault share one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InventoryKey {
    Container(usize),
    Pos(BlockPos),
}

#[must_use]
pub fn inventory_key(world: &Arc<World>, position: &BlockPos) -> Option<InventoryKey> {
    let entity = world.get_block_entity(position)?;
    if let Some(vault) = downcast_block_entity::<ItemVaultBlockEntity>(&entity) {
        return Some(InventoryKey::Pos(vault.controller_pos()));
    }
    if let Some(inventory) = entity.get_inventory() {
        return Some(InventoryKey::Container(
            Arc::as_ptr(&inventory).cast::<u8>() as usize,
        ));
    }
    Some(InventoryKey::Pos(*position))
}

/// `ItemHandlerHelper.canItemStacksStack`.
pub(in crate::mods::create) fn can_stack(a: &ItemStack, b: &ItemStack) -> bool {
    a.are_items_and_components_equal(b)
}

/// `ItemStackHandler.insertItem` on one slot: up to the stack's size into an
/// empty slot, or onto a stack of the same kind; what did not fit.
pub fn insert_into_slot(
    slots: &mut [ItemStack],
    slot: usize,
    stack: &ItemStack,
    simulate: bool,
) -> ItemStack {
    let Some(in_slot) = slots.get_mut(slot) else {
        return stack.clone();
    };
    if stack.is_empty() {
        return ItemStack::EMPTY.clone();
    }
    let limit = stack.get_max_stack_size();
    let accepted = if in_slot.is_empty() {
        limit
    } else if can_stack(in_slot, stack) {
        limit.saturating_sub(in_slot.item_count)
    } else {
        return stack.clone();
    }
    .min(stack.item_count);
    if !simulate {
        if in_slot.is_empty() {
            *in_slot = stack.copy_with_count(accepted);
        } else {
            in_slot.increment(accepted);
        }
    }
    stack.copy_with_count(stack.item_count - accepted)
}

/// `ItemStackHandler.extractItem` on one slot: at most a stack's worth of
/// what the slot holds.
pub fn extract_from_slot(
    slots: &mut [ItemStack],
    slot: usize,
    amount: u8,
    simulate: bool,
) -> ItemStack {
    let Some(in_slot) = slots.get_mut(slot) else {
        return ItemStack::EMPTY.clone();
    };
    if in_slot.is_empty() || amount == 0 {
        return ItemStack::EMPTY.clone();
    }
    let to_extract = amount.min(in_slot.get_max_stack_size());
    if in_slot.item_count <= to_extract {
        if simulate {
            return in_slot.clone();
        }
        return std::mem::replace(in_slot, ItemStack::EMPTY.clone());
    }
    if simulate {
        return in_slot.copy_with_count(to_extract);
    }
    in_slot.split(to_extract)
}

/// Inserts `stack` into `slots` (matching stacks first, then empty slots);
/// returns what did not fit.
#[must_use]
pub fn insert_into_slice(slots: &mut [ItemStack], stack: &ItemStack, simulate: bool) -> ItemStack {
    if stack.is_empty() {
        return ItemStack::EMPTY.clone();
    }
    let max = stack.get_max_stack_size();
    let mut remaining = stack.item_count;
    if stack.is_stackable() {
        for slot in slots.iter_mut() {
            if remaining == 0 {
                break;
            }
            if slot.is_empty() || !can_stack(slot, stack) {
                continue;
            }
            let accepted = max.saturating_sub(slot.item_count).min(remaining);
            if !simulate {
                slot.increment(accepted);
            }
            remaining -= accepted;
        }
    }
    for slot in slots.iter_mut() {
        if remaining == 0 {
            break;
        }
        if !slot.is_empty() {
            continue;
        }
        let accepted = max.min(remaining);
        if !simulate {
            *slot = stack.copy_with_count(accepted);
        }
        remaining -= accepted;
    }
    if remaining == 0 {
        ItemStack::EMPTY.clone()
    } else {
        stack.copy_with_count(remaining)
    }
}

/// `ItemHandlerHelper.insertItem`: into the first slot that takes some of
/// `stack`; what did not fit.
fn insert_anywhere(handler: &dyn ItemHandler, stack: &ItemStack, simulate: bool) -> ItemStack {
    let mut remaining = stack.clone();
    for slot in 0..handler.slots() {
        if !handler.is_item_valid(slot, &remaining) {
            continue;
        }
        let rest = handler.insert(slot, &remaining, simulate);
        if rest.item_count != remaining.item_count {
            return rest;
        }
        remaining = rest;
    }
    remaining
}

/// `ItemHandlerHelper.insertItemStacked`: into stacks of the same kind
/// first, then into empty slots; what did not fit.
#[must_use]
pub fn insert_stacked(handler: &dyn ItemHandler, stack: &ItemStack, simulate: bool) -> ItemStack {
    if stack.is_empty() {
        return ItemStack::EMPTY.clone();
    }
    if !stack.is_stackable() {
        return insert_anywhere(handler, stack, simulate);
    }
    let mut remaining = stack.clone();
    for slot in 0..handler.slots() {
        if remaining.is_empty() {
            break;
        }
        let in_slot = handler.stack_in_slot(slot);
        if in_slot.is_empty() || !can_stack(&remaining, &in_slot) {
            continue;
        }
        remaining = handler.insert(slot, &remaining, simulate);
    }
    if remaining.is_empty() {
        return remaining;
    }
    for slot in 0..handler.slots() {
        if handler.stack_in_slot(slot).is_empty() {
            remaining = handler.insert(slot, &remaining, simulate);
            if remaining.is_empty() {
                break;
            }
        }
    }
    remaining
}

/// `ItemHelper.ExtractionCountMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionCountMode {
    /// Only when the matching stacks hold `amount` between them.
    Exactly,
    /// Whatever the matching stacks hold, up to `amount`.
    UpTo,
}

/// `ItemHelper.extract`: what the matching stacks of `handler` give.
///
/// That is up to `amount` of one kind; nothing at all when `Exactly` and
/// they hold less. The first kind found that runs short is set aside for a
/// kind that has enough.
#[must_use]
pub fn extract(
    handler: &dyn ItemHandler,
    mut test: impl FnMut(&ItemStack) -> bool,
    mode: ExtractionCountMode,
    amount: u8,
    simulate: bool,
) -> ItemStack {
    let mut extracting = ItemStack::EMPTY.clone();
    let amount_required = mode == ExtractionCountMode::Exactly;
    let mut check_has_enough = amount_required;
    let mut has_enough = !amount_required;
    let mut potential_other_match = false;
    let mut blacklisted: Option<ItemStack> = None;
    'extraction: loop {
        extracting.clear();
        for slot in 0..handler.slots() {
            let slot_stack = handler.stack_in_slot(slot);
            if slot_stack.is_empty() {
                continue;
            }
            let wanted = amount.saturating_sub(extracting.item_count);
            let stack = handler.extract(slot, wanted.min(slot_stack.get_max_stack_size()), true);
            if stack.is_empty()
                || !test(&stack)
                || blacklisted
                    .as_ref()
                    .is_some_and(|banned| can_stack(banned, &stack))
            {
                continue;
            }
            if !extracting.is_empty() && !can_stack(&stack, &extracting) {
                potential_other_match = true;
                continue;
            }
            if extracting.is_empty() {
                extracting = stack.clone();
            } else {
                extracting.increment(stack.item_count);
            }
            if !simulate && has_enough {
                handler.extract(slot, stack.item_count, false);
            }
            if extracting.item_count >= amount {
                if check_has_enough {
                    has_enough = true;
                    check_has_enough = false;
                    continue 'extraction;
                }
                break 'extraction;
            }
        }
        if !extracting.is_empty() && !has_enough && potential_other_match {
            blacklisted = Some(extracting.clone());
            potential_other_match = false;
            continue;
        }
        if check_has_enough {
            check_has_enough = false;
        } else {
            break 'extraction;
        }
    }
    if amount_required && extracting.item_count < amount {
        return ItemStack::EMPTY.clone();
    }
    extracting
}

/// `NbtUtils.writeBlockPos`: 1.21.1 `IntArray([x, y, z])`.
pub fn write_block_pos(nbt: &mut NbtCompound, key: &str, pos: BlockPos) {
    nbt.put(key, NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]));
}

/// Catnip `NBTHelper.readBlockPos`: reads 1.21.1 `IntArray([x, y, z])` and
/// falls back to the legacy `{ X, Y, Z }` compound.
#[must_use]
pub fn read_block_pos(nbt: &NbtCompound, key: &str) -> Option<BlockPos> {
    if let Some([x, y, z]) = nbt.get_int_array(key) {
        return Some(BlockPos::new(*x, *y, *z));
    }
    let compound = nbt.get_compound(key)?;
    Some(BlockPos::new(
        read_int_widened(compound, "X")?,
        read_int_widened(compound, "Y")?,
        read_int_widened(compound, "Z")?,
    ))
}

/// Vanilla `CompoundTag.getInt`: widens `Byte`/`Short`/`Int`/`Long` numeric tags.
#[must_use]
pub fn read_int_widened(nbt: &NbtCompound, key: &str) -> Option<i32> {
    match nbt.get(key)? {
        NbtTag::Int(n) => Some(*n),
        NbtTag::Byte(n) => Some(i32::from(*n)),
        NbtTag::Short(n) => Some(i32::from(*n)),
        NbtTag::Long(n) => i32::try_from(*n).ok(),
        _ => None,
    }
}

/// The most slots a saved stack handler may say it has.
const MAX_HANDLER_SLOTS: usize = 1024;

/// `ItemStackHandler.serializeNBT`: the size, and the non-empty stacks by slot.
pub fn write_stacks(stacks: &[ItemStack], nbt: &mut NbtCompound) {
    let mut list = Vec::new();
    for (slot, stack) in stacks.iter().enumerate() {
        if stack.is_empty() {
            continue;
        }
        let mut item = NbtCompound::new();
        item.put_int("Slot", slot as i32);
        stack.write_item_stack(&mut item);
        list.push(NbtTag::Compound(item));
    }
    nbt.put_list("Items", list);
    nbt.put_int("Size", stacks.len() as i32);
}

/// `ItemStackHandler.deserializeNBT`: the stacks as `write_stacks` saved
/// them, in as many slots as it says; accepts `Slot` as any integer tag and
/// infers the size from `Items` when `Size` is omitted.
#[must_use]
pub fn read_stacks(nbt: &NbtCompound) -> Option<Vec<ItemStack>> {
    let items = nbt.get_list("Items");
    let explicit_size = read_int_widened(nbt, "Size").and_then(|s| usize::try_from(s).ok());
    let size = if let Some(size) = explicit_size {
        size
    } else {
        let items = items?;
        let max_slot = items
            .iter()
            .filter_map(|tag| tag.extract_compound())
            .filter_map(|item| read_int_widened(item, "Slot"))
            .filter_map(|slot| usize::try_from(slot).ok())
            .max();
        max_slot.map_or(0, |slot| slot + 1)
    };
    if size > MAX_HANDLER_SLOTS {
        return None;
    }
    let mut stacks = vec![ItemStack::EMPTY.clone(); size];
    for tag in items.unwrap_or(&[]) {
        if let NbtTag::Compound(item) = tag
            && let Some(stack) = ItemStack::read_item_stack(item)
            && let Some(slot) = read_int_widened(item, "Slot").and_then(|s| usize::try_from(s).ok())
            && let Some(entry) = stacks.get_mut(slot)
        {
            *entry = stack;
        }
    }
    Some(stacks)
}

/// `VersionedInventoryTrackerBehaviour`: an extractor that found nothing in
/// an inventory waits for the inventory's contents to change before it
/// looks there again.
#[derive(Default)]
pub struct VersionedInventoryTracker {
    /// The inventory waited for, with what it held then: its kinds, and
    /// their counts.
    awaiting: Mutex<Option<(BlockPos, u64, u64)>>,
}

impl VersionedInventoryTracker {
    /// Forgets what it waited for.
    pub fn reset(&self) {
        *self
            .awaiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Whether the inventory at `at` still holds what it held when the
    /// extractor gave up on it.
    pub fn still_waiting(&self, handler: &dyn ItemHandler, at: BlockPos) -> bool {
        let awaiting = self
            .awaiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        awaiting.is_some_and(|(position, kinds, counts)| {
            position == at && {
                let (now_kinds, now_counts) = version(handler);
                now_kinds == kinds && now_counts == counts
            }
        })
    }

    /// Waits for the inventory at `at` to change.
    pub fn await_new_version(&self, handler: &dyn ItemHandler, at: BlockPos) {
        let (kinds, counts) = version(handler);
        *self
            .awaiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((at, kinds, counts));
    }
}

/// `VersionedInventoryWrapper.getId` and `getVersion`: what the inventory
/// holds by kind, and by count, in either case by slot.
fn version(handler: &dyn ItemHandler) -> (u64, u64) {
    let mut kinds = FxHasher::default();
    let mut counts = FxHasher::default();
    for slot in 0..handler.slots() {
        let stack = handler.stack_in_slot(slot);
        if stack.is_empty() {
            continue;
        }
        slot.hash(&mut kinds);
        stack.item.namespaced_key().hash(&mut kinds);
        for (component, data) in &stack.patch {
            component.hash(&mut kinds);
            if let Some(data) = data {
                data.get_hash().hash(&mut kinds);
            }
        }
        for component in &stack.modded {
            component.type_id.hash(&mut kinds);
            if let Some(value) = &component.value {
                hash_tag(value, &mut kinds);
            }
        }
        slot.hash(&mut counts);
        stack.item_count.hash(&mut counts);
    }
    (kinds.finish(), counts.finish())
}

/// An NBT tag's worth, for a hash. A compound's tags are summed, as a map
/// has no order to hash by.
fn hash_tag(tag: &NbtTag, hasher: &mut FxHasher) {
    std::mem::discriminant(tag).hash(hasher);
    match tag {
        NbtTag::End => {}
        NbtTag::Byte(value) => value.hash(hasher),
        NbtTag::Short(value) => value.hash(hasher),
        NbtTag::Int(value) => value.hash(hasher),
        NbtTag::Long(value) => value.hash(hasher),
        NbtTag::Float(value) => value.to_bits().hash(hasher),
        NbtTag::Double(value) => value.to_bits().hash(hasher),
        NbtTag::ByteArray(value) => value.hash(hasher),
        NbtTag::String(value) => value.hash(hasher),
        NbtTag::List(value) => {
            value.len().hash(hasher);
            for tag in value {
                hash_tag(tag, hasher);
            }
        }
        NbtTag::Compound(value) => {
            let mut sum = 0u64;
            for (key, tag) in &value.child_tags {
                let mut entry = FxHasher::default();
                key.hash(&mut entry);
                hash_tag(tag, &mut entry);
                sum = sum.wrapping_add(entry.finish());
            }
            sum.hash(hasher);
        }
        NbtTag::IntArray(value) => value.hash(hasher),
        NbtTag::LongArray(value) => value.hash(hasher),
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::item::Item;

    use super::*;

    fn stack(item: &str, count: u8) -> ItemStack {
        ItemStack::new(count, Item::from_registry_key(item).unwrap())
    }

    fn inventory(stacks: &[ItemStack]) -> Container {
        let inventory = Arc::new(pumpkin_inventory::inventory::SimpleInventory::new(
            stacks.len().max(3),
        ));
        for (slot, stack) in stacks.iter().enumerate() {
            inventory.set_stack(slot, stack.clone());
        }
        Container(inventory)
    }

    fn contents(inventory: &Container) -> Vec<(u16, u8)> {
        (0..inventory.0.size())
            .map(|slot| {
                let stack = inventory.0.get_stack(slot);
                (stack.get_item().id, stack.item_count)
            })
            .collect()
    }

    #[test]
    fn extract_upto_takes_the_matching_stacks_in_turn_and_no_more_than_they_hold() {
        let iron = stack("minecraft:iron_ingot", 3);
        let gold = stack("minecraft:gold_ingot", 5);
        let inventory = inventory(&[iron.clone(), gold, iron, stack("minecraft:iron_ingot", 10)]);
        let taken = extract(
            &inventory,
            |stack| stack.get_item().id == Item::IRON_INGOT.id,
            ExtractionCountMode::UpTo,
            8,
            false,
        );
        assert_eq!(
            (taken.get_item().id, taken.item_count),
            (Item::IRON_INGOT.id, 8)
        );
        // The matching stacks are emptied in turn until the amount is together; the gold
        // is never touched, and a stack gives only what it holds.
        assert_eq!(
            contents(&inventory),
            vec![
                (0, 0),
                (Item::GOLD_INGOT.id, 5),
                (0, 0),
                (Item::IRON_INGOT.id, 8),
            ]
        );
    }

    #[test]
    fn extract_exactly_takes_nothing_without_enough_and_skips_a_short_kind() {
        let inventory = inventory(&[
            stack("minecraft:iron_ingot", 3),
            stack("minecraft:gold_ingot", 5),
            stack("minecraft:gold_ingot", 5),
        ]);
        let anything = |_: &ItemStack| true;
        let taken = extract(
            &inventory,
            anything,
            ExtractionCountMode::Exactly,
            12,
            false,
        );
        assert!(
            taken.is_empty(),
            "12 of nothing: the simulation takes nothing"
        );
        assert_eq!(contents(&inventory)[0].1, 3);

        // 10: the iron runs short, so the gold is taken instead.
        let taken = extract(
            &inventory,
            anything,
            ExtractionCountMode::Exactly,
            10,
            false,
        );
        assert_eq!(
            (taken.get_item().id, taken.item_count),
            (Item::GOLD_INGOT.id, 10)
        );
        assert_eq!(
            contents(&inventory),
            vec![(Item::IRON_INGOT.id, 3), (0, 0), (0, 0)]
        );
    }

    #[test]
    fn extract_simulated_leaves_the_inventory() {
        let inventory = inventory(&[stack("minecraft:iron_ingot", 7)]);
        let taken = extract(
            &inventory,
            |_: &ItemStack| true,
            ExtractionCountMode::UpTo,
            4,
            true,
        );
        assert_eq!(taken.item_count, 4);
        assert_eq!(contents(&inventory)[0].1, 7);
    }

    #[test]
    fn insert_stacked_fills_stacks_of_the_kind_before_empty_slots() {
        let inventory = inventory(&[
            stack("minecraft:iron_ingot", 60),
            stack("minecraft:gold_ingot", 64),
            ItemStack::EMPTY.clone(),
        ]);
        let rest = insert_stacked(&inventory, &stack("minecraft:iron_ingot", 10), false);
        assert_eq!(rest.item_count, 0);
        assert_eq!(
            contents(&inventory),
            vec![
                (Item::IRON_INGOT.id, 64),
                (Item::GOLD_INGOT.id, 64),
                (Item::IRON_INGOT.id, 6),
            ]
        );
        // What does not fit stays with the caller, and a simulation puts nothing: 58 go,
        // 12 stay.
        let rest = insert_stacked(&inventory, &stack("minecraft:iron_ingot", 70), true);
        assert_eq!(rest.item_count, 12);
        assert_eq!(contents(&inventory)[2], (Item::IRON_INGOT.id, 6));
    }

    #[test]
    fn the_tracker_waits_for_the_inventory_to_change() {
        let tracker = VersionedInventoryTracker::default();
        let inventory = inventory(&[stack("minecraft:iron_ingot", 3), ItemStack::EMPTY.clone()]);
        let at = BlockPos::new(1, 2, 3);
        assert!(!tracker.still_waiting(&inventory, at));
        tracker.await_new_version(&inventory, at);
        assert!(tracker.still_waiting(&inventory, at));
        inventory.0.set_stack(1, stack("minecraft:iron_ingot", 1));
        assert!(!tracker.still_waiting(&inventory, at));
        tracker.await_new_version(&inventory, at);
        // The same items in the same counts, moved between slots, are a change too.
        inventory.0.set_stack(0, ItemStack::EMPTY.clone());
        assert!(!tracker.still_waiting(&inventory, at));
        tracker.await_new_version(&inventory, at);
        assert!(tracker.still_waiting(&inventory, at));
        assert!(!tracker.still_waiting(&inventory, BlockPos::new(4, 5, 6)));
        tracker.reset();
        assert!(!tracker.still_waiting(&inventory, at));
    }
}
