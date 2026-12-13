//! Create's item vault (`create:item_vault`) and horizontal multiblock
//! connectivity (`ConnectivityHandler`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.vault` and
//! `com.simibubi.create.api.connectivity`.

use std::any::Any;
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, BlockStateId, HorizontalFacingExt, mods,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::inventory::{self, Handler, ItemHandler};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnPlaceArgs, PathComputationType,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, is_replaceable, set_props};
use crate::mods::create::kinetics::belt::{read_block_pos, write_block_pos};
use crate::mods::create::wrench;
use crate::world::World;

pub const ITEM_VAULT: &str = "create:item_vault";

/// `CLogistics.vaultCapacity` default: 20 stacks per vault block.
pub const VAULT_CAPACITY: usize = 20;
/// `ItemVaultBlockEntity.getMaxWidth`.
const MAX_WIDTH: i32 = 3;

/// `ItemVaultBlockEntity.getMaxLength(radius)`: up to `radius * 3`.
const fn max_length(radius: i32) -> i32 {
    radius * 3
}

/// `ItemVaultBlock.isVault`.
#[must_use]
pub fn is_vault(state: BlockStateId) -> bool {
    Block::from_state_id(state).name == ITEM_VAULT
}

/// `ItemVaultBlock.getVaultBlockAxis`.
#[must_use]
pub fn vault_axis(state: BlockStateId) -> Option<Axis> {
    if !is_vault(state) {
        return None;
    }
    match mods::state_prop(state, "axis") {
        Some("x") => Some(Axis::X),
        Some("z") => Some(Axis::Z),
        _ => None,
    }
}

const fn axis_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "x",
        Axis::Z | Axis::Y => "z",
    }
}

/// Offset within a horizontal vault multiblock (`ConnectivityHandler` /
/// `ItemVaultBlockEntity.initCapability`).
const fn vault_member_pos(
    origin: BlockPos,
    axis: Axis,
    y_offset: i32,
    x_offset: i32,
    z_offset: i32,
) -> BlockPos {
    match axis {
        Axis::X => BlockPos::new(
            origin.0.x + y_offset,
            origin.0.y + x_offset,
            origin.0.z + z_offset,
        ),
        Axis::Z | Axis::Y => BlockPos::new(
            origin.0.x + x_offset,
            origin.0.y + z_offset,
            origin.0.z + y_offset,
        ),
    }
}

#[derive(Clone, Copy)]
struct MultiState {
    controller: Option<BlockPos>,
    last_known_pos: Option<BlockPos>,
    radius: i32,
    length: i32,
    update_connectivity: bool,
}

impl Default for MultiState {
    fn default() -> Self {
        Self {
            controller: None,
            last_known_pos: None,
            radius: 1,
            length: 1,
            update_connectivity: false,
        }
    }
}

/// Create's `ItemVaultBlockEntity`.
pub struct ItemVaultBlockEntity {
    position: BlockPos,
    inventory: Mutex<Vec<ItemStack>>,
    multi: Mutex<MultiState>,
    comparator_dirty: AtomicBool,
    changed: AtomicBool,
}

impl ItemVaultBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            inventory: Mutex::new(vec![ItemStack::EMPTY.clone(); VAULT_CAPACITY]),
            multi: Mutex::new(MultiState {
                last_known_pos: None,
                ..MultiState::default()
            }),
            comparator_dirty: AtomicBool::new(false),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let vault = Self::new(position);
        let controller = read_block_pos(nbt, "Controller").filter(|c| *c != position);
        let is_controller = controller.is_none();
        let radius = if is_controller {
            nbt.get_int("Size").unwrap_or(1).clamp(1, MAX_WIDTH)
        } else {
            1
        };
        let length = if is_controller {
            nbt.get_int("Length")
                .unwrap_or(1)
                .clamp(1, max_length(radius))
        } else {
            1
        };
        *vault
            .multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = MultiState {
            controller,
            last_known_pos: read_block_pos(nbt, "LastKnownPos"),
            radius,
            length,
            update_connectivity: nbt.get("Uninitialized").is_some(),
        };
        if let Some(inv_nbt) = nbt.get_compound("Inventory")
            && let Some(mut loaded) = inventory::read_stacks(inv_nbt)
        {
            if loaded.len() < VAULT_CAPACITY {
                loaded.resize(VAULT_CAPACITY, ItemStack::EMPTY.clone());
            }
            *vault
                .inventory
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded;
        }
        vault
    }

    fn multi(&self) -> MultiState {
        *self
            .multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_controller(&self) -> bool {
        let controller = self.multi().controller;
        controller.is_none_or(|c| c == self.position)
    }

    pub(super) fn controller_pos(&self) -> BlockPos {
        self.multi().controller.unwrap_or(self.position)
    }

    fn controller_be(self: &Arc<Self>, world: &World) -> Option<Arc<Self>> {
        if self.is_controller() {
            return Some(Arc::clone(self));
        }
        vault_at(world, &self.controller_pos())
    }

    fn axis(&self, world: &World) -> Option<Axis> {
        vault_axis(world.get_block_state_id(&self.position))
    }

    /// `removeController`: resets this block back to a 1x1x1 controller and
    /// flags it to reconnect on the next tick.
    fn remove_controller(&self, world: &Arc<World>) {
        let mut state = self
            .multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.update_connectivity = true;
        state.controller = None;
        state.radius = 1;
        state.length = 1;
        drop(state);
        let block_state = world.get_block_state_id(&self.position);
        if is_vault(block_state) && mods::state_prop(block_state, "large") == Some("true") {
            world.set_block_state(
                &self.position,
                set_props(
                    Block::from_state_id(block_state),
                    block_state,
                    &[("large", "false")],
                ),
                BlockFlags::NOTIFY_LISTENERS,
            );
        }
        self.sync(world);
    }

    fn set_controller(&self, world: &Arc<World>, controller: BlockPos) {
        let changed = {
            let mut state = self
                .multi
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next = (controller != self.position).then_some(controller);
            if state.controller == next {
                false
            } else {
                state.controller = next;
                true
            }
        };
        if changed {
            self.sync(world);
        }
    }

    fn set_dimensions(&self, radius: i32, length: i32) {
        let mut state = self
            .multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.radius = radius;
        state.length = length;
        state.update_connectivity = false;
    }

    /// `notifyMultiUpdated`: keeps `large` in sync with `radius > 2` and
    /// sends the block entity data to clients.
    fn notify_multi_updated(&self, world: &Arc<World>) {
        let radius = self.multi().radius;
        let block_state = world.get_block_state_id(&self.position);
        if is_vault(block_state) {
            let want_large = bool_str(radius > 2);
            if mods::state_prop(block_state, "large") != Some(want_large) {
                world.set_block_state(
                    &self.position,
                    set_props(
                        Block::from_state_id(block_state),
                        block_state,
                        &[("large", want_large)],
                    ),
                    BlockFlags::NOTIFY_LISTENERS,
                );
            }
        }
        self.sync(world);
    }

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    fn update_connectivity(self: &Arc<Self>, world: &Arc<World>) {
        self.multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update_connectivity = false;
        if !self.is_controller() {
            return;
        }
        form_multi(world, self.position);
    }

    /// Builds a `CombinedVaultHandler` spanning every part of the vault
    /// multiblock that `self` belongs to.
    pub(crate) fn combined_handler(self: &Arc<Self>, world: &World) -> Option<Handler> {
        let controller = self.controller_be(world)?;
        let axis = controller.axis(world)?;
        let multi = controller.multi();
        let mut parts = Vec::with_capacity((multi.length * multi.radius * multi.radius) as usize);
        for y_off in 0..multi.length {
            for x_off in 0..multi.radius {
                for z_off in 0..multi.radius {
                    let pos = vault_member_pos(controller.position, axis, y_off, x_off, z_off);
                    if let Some(part) = vault_at(world, &pos) {
                        parts.push(part);
                    }
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        Some(Arc::new(CombinedVaultHandler { parts }) as Handler)
    }
}

/// `SameSizeCombinedInvWrapper` across all `ItemVaultBlockEntity` parts of a
/// multiblock vault (`VAULT_CAPACITY` slots per part).
struct CombinedVaultHandler {
    parts: Vec<Arc<ItemVaultBlockEntity>>,
}

impl CombinedVaultHandler {
    fn notify_changed(&self, part_index: usize) {
        if let Some(part) = self.parts.get(part_index) {
            part.changed.store(true, Ordering::Relaxed);
        }
        for part in &self.parts {
            part.comparator_dirty.store(true, Ordering::Relaxed);
        }
    }
}

impl ItemHandler for CombinedVaultHandler {
    fn slots(&self) -> usize {
        self.parts.len() * VAULT_CAPACITY
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        let part_idx = slot / VAULT_CAPACITY;
        let local = slot % VAULT_CAPACITY;
        let Some(part) = self.parts.get(part_idx) else {
            return ItemStack::EMPTY.clone();
        };
        part.inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(local)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if stack.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let part_idx = slot / VAULT_CAPACITY;
        let local = slot % VAULT_CAPACITY;
        let Some(part) = self.parts.get(part_idx) else {
            return stack.clone();
        };
        let mut inv = part
            .inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(in_slot) = inv.get_mut(local) else {
            return stack.clone();
        };
        let limit = stack.get_max_stack_size();
        let accepted = if in_slot.is_empty() {
            limit
        } else if in_slot.are_items_and_components_equal(stack) {
            limit.saturating_sub(in_slot.item_count)
        } else {
            return stack.clone();
        }
        .min(stack.item_count);
        if accepted == 0 {
            return stack.clone();
        }
        if !simulate {
            if in_slot.is_empty() {
                *in_slot = stack.copy_with_count(accepted);
            } else {
                in_slot.increment(accepted);
            }
            drop(inv);
            self.notify_changed(part_idx);
        }
        stack.copy_with_count(stack.item_count - accepted)
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let part_idx = slot / VAULT_CAPACITY;
        let local = slot % VAULT_CAPACITY;
        let Some(part) = self.parts.get(part_idx) else {
            return ItemStack::EMPTY.clone();
        };
        let mut inv = part
            .inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(in_slot) = inv.get_mut(local) else {
            return ItemStack::EMPTY.clone();
        };
        if in_slot.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let taken = amount
            .min(in_slot.item_count)
            .min(in_slot.get_max_stack_size());
        let extracted = in_slot.copy_with_count(taken);
        if !simulate {
            in_slot.decrement(taken);
            drop(inv);
            self.notify_changed(part_idx);
        }
        extracted
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl ItemVaultBlockEntity {
    fn write_data(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let state = self.multi();
        if state.update_connectivity {
            nbt.put_bool("Uninitialized", true);
        }
        if let Some(last) = state.last_known_pos {
            write_block_pos(last, "LastKnownPos", nbt);
        }
        if let Some(controller) = state.controller.filter(|c| *c != self.position) {
            write_block_pos(controller, "Controller", nbt);
        } else {
            nbt.put_int("Size", state.radius);
            nbt.put_int("Length", state.length);
        }
        if client_packet {
            return;
        }
        nbt.put_string("StorageType", "CombinedInv".to_owned());
        let mut inv_nbt = NbtCompound::new();
        inventory::write_stacks(
            &self
                .inventory
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            &mut inv_nbt,
        );
        nbt.put_compound("Inventory", inv_nbt);
    }

    /// Marks the chunk dirty without sending inventory packets to clients
    /// (`ItemVaultBlockEntity.onContentsChanged` calls `blockEntityChanged`,
    /// not `sendData`).
    fn mark_contents_dirty(&self, world: &Arc<World>) {
        let mut nbt = NbtCompound::new();
        self.write_internal(&mut nbt);
        world.add_block_entity_nbt(self.position, &nbt);
    }
}

impl BlockEntity for ItemVaultBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if self.changed.swap(false, Ordering::Relaxed) {
            self.mark_contents_dirty(world);
        }
        let state = self.multi();
        if let Some(last) = state.last_known_pos {
            if last != self.position {
                self.remove_controller(world);
                self.multi
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .last_known_pos = Some(self.position);
                return;
            }
        } else {
            self.multi
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last_known_pos = Some(self.position);
        }
        if state.update_connectivity
            && let Some(this) = vault_at(world, &self.position)
        {
            this.update_connectivity(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ITEM_VAULT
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

    /// `ItemVaultBlock.onRemove`: drops this block's stacks and splits the
    /// multiblock so surviving parts can re-form.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let at = position.to_centered_f64();
        let stacks = std::mem::replace(
            &mut *self
                .inventory
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![ItemStack::EMPTY.clone(); VAULT_CAPACITY],
        );
        for stack in stacks {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
        let state = self.multi();
        if let Some(controller_pos) = state.controller.filter(|c| *c != *position) {
            if let Some(controller) = vault_at(world, &controller_pos) {
                let ctrl_state = controller.multi();
                if let Some(axis) = controller.axis(world) {
                    split_vault_box(
                        world,
                        controller_pos,
                        axis,
                        ctrl_state.radius,
                        ctrl_state.length,
                        Some(*position),
                    );
                }
            }
        } else if state.radius > 1 || state.length > 1 {
            // `self` was the controller and its block state was already overwritten,
            // so probe both horizontal axes to find its surviving members.
            for axis in [Axis::X, Axis::Z] {
                split_vault_box(
                    world,
                    *position,
                    axis,
                    state.radius,
                    state.length,
                    Some(*position),
                );
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The item vault block entity at `position`.
#[must_use]
pub fn vault_at(world: &World, position: &BlockPos) -> Option<Arc<ItemVaultBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `ConnectivityHandler.formMulti` for horizontal-axis item vaults.
fn form_multi(world: &Arc<World>, start_pos: BlockPos) {
    let Some(start_vault) = vault_at(world, &start_pos) else {
        return;
    };
    let Some(main_axis) = start_vault.axis(world) else {
        return;
    };
    let min_y = start_pos.0.y - MAX_WIDTH;
    let mut frontier = VecDeque::new();
    frontier.push_back(start_pos);
    let mut visited = HashSet::new();
    let mut creation_queue: BinaryHeap<(i32, i32, i32, i32)> = BinaryHeap::new();

    while let Some(part_pos) = frontier.pop_front() {
        if !visited.insert(part_pos) {
            continue;
        }
        if let Some(part) = vault_at(world, &part_pos) {
            let amount = try_form_multi(world, &part, true);
            if amount > 1 {
                creation_queue.push((amount, part_pos.0.x, part_pos.0.y, part_pos.0.z));
            }
        }
        for delta in [(-1, 0, 0), (0, -1, 0), (0, 0, -1)] {
            let next = BlockPos::new(
                part_pos.0.x + delta.0,
                part_pos.0.y + delta.1,
                part_pos.0.z + delta.2,
            );
            if next.0.y <= min_y || visited.contains(&next) {
                continue;
            }
            if let Some(next_vault) = vault_at(world, &next)
                && next_vault.axis(world) == Some(main_axis)
            {
                frontier.push_back(next);
            }
        }
    }

    visited.clear();
    while let Some((_, x, y, z)) = creation_queue.pop() {
        let pos = BlockPos::new(x, y, z);
        if !visited.insert(pos) {
            continue;
        }
        if let Some(to_create) = vault_at(world, &pos) {
            let _ = try_form_multi(world, &to_create, false);
        }
    }
}

/// `ConnectivityHandler.tryToFormNewMulti`.
fn try_form_multi(world: &Arc<World>, be: &Arc<ItemVaultBlockEntity>, simulate: bool) -> i32 {
    if !be.is_controller() {
        return 0;
    }
    let mut best_width = 1;
    let mut best_amount = -1;
    for width in 1..=MAX_WIDTH {
        let amount = try_form_multi_of_width(world, be, width, true);
        if amount < best_amount {
            continue;
        }
        best_width = width;
        best_amount = amount;
    }
    if best_amount <= 0 {
        return 0;
    }
    if !simulate {
        let current = be.multi();
        if current.radius == best_width
            && current.radius * current.radius * current.length == best_amount
        {
            return best_amount;
        }
        split_multi(world, be);
        let _ = try_form_multi_of_width(world, be, best_width, false);
        let height = best_amount / best_width / best_width;
        be.set_dimensions(best_width, height);
        be.notify_multi_updated(world);
    }
    best_amount
}

/// `ConnectivityHandler.tryToFormNewMultiOfWidth` for horizontal vaults.
fn try_form_multi_of_width(
    world: &Arc<World>,
    be: &Arc<ItemVaultBlockEntity>,
    width: i32,
    simulate: bool,
) -> i32 {
    let Some(axis) = be.axis(world) else {
        return 0;
    };
    let origin = be.position;
    let limit = max_length(width);
    let mut amount = 0;
    let mut height = 0;

    'search: for y_off in 0..limit {
        for x_off in 0..width {
            for z_off in 0..width {
                let pos = vault_member_pos(origin, axis, y_off, x_off, z_off);
                let Some(part) = vault_at(world, &pos) else {
                    break 'search;
                };
                let Some(controller) = part.controller_be(world) else {
                    break 'search;
                };
                let ctrl_state = controller.multi();
                let other_width = ctrl_state.radius;
                if other_width > width {
                    break 'search;
                }
                if other_width == width && ctrl_state.length == limit {
                    break 'search;
                }
                if controller.axis(world) != Some(axis) {
                    break 'search;
                }
                let con_pos = controller.position;
                if con_pos != origin {
                    if axis == Axis::Z && con_pos.0.x < origin.0.x {
                        break 'search;
                    }
                    if con_pos.0.y < origin.0.y {
                        break 'search;
                    }
                    if axis == Axis::X && con_pos.0.z < origin.0.z {
                        break 'search;
                    }
                    if axis == Axis::Z && con_pos.0.x + other_width > origin.0.x + width {
                        break 'search;
                    }
                    if con_pos.0.y + other_width > origin.0.y + width {
                        break 'search;
                    }
                    if axis == Axis::X && con_pos.0.z + other_width > origin.0.z + width {
                        break 'search;
                    }
                }
            }
        }
        amount += width * width;
        height += 1;
    }

    if simulate {
        return amount;
    }

    for y_off in 0..height {
        for x_off in 0..width {
            for z_off in 0..width {
                let pos = vault_member_pos(origin, axis, y_off, x_off, z_off);
                if pos == origin {
                    continue;
                }
                let Some(part) = vault_at(world, &pos) else {
                    continue;
                };
                split_multi(world, &part);
                part.set_controller(world, origin);
                part.set_dimensions(width, height);
                part.notify_multi_updated(world);
            }
        }
    }
    amount
}

/// `ConnectivityHandler.splitMulti`.
fn split_multi(world: &Arc<World>, any_part: &Arc<ItemVaultBlockEntity>) {
    let Some(controller) = any_part.controller_be(world) else {
        return;
    };
    let state = controller.multi();
    if state.radius == 1 && state.length == 1 {
        return;
    }
    let Some(axis) = controller.axis(world) else {
        return;
    };
    split_vault_box(
        world,
        controller.position,
        axis,
        state.radius,
        state.length,
        None,
    );
}

fn split_vault_box(
    world: &Arc<World>,
    origin: BlockPos,
    axis: Axis,
    width: i32,
    length: i32,
    skip: Option<BlockPos>,
) {
    for y_off in 0..length {
        for x_off in 0..width {
            for z_off in 0..width {
                let pos = vault_member_pos(origin, axis, y_off, x_off, z_off);
                if skip == Some(pos) {
                    continue;
                }
                let Some(part) = vault_at(world, &pos) else {
                    continue;
                };
                if part.controller_pos() != origin {
                    continue;
                }
                part.remove_controller(world);
            }
        }
    }
}

/// `ItemHelper.calcRedstoneFromInventory` over a vault's combined handler.
fn vault_comparator_output(world: &World, position: &BlockPos) -> u8 {
    let Some(vault) = vault_at(world, position) else {
        return 0;
    };
    let Some(handler) = vault.combined_handler(world) else {
        return 0;
    };
    let slots = handler.slots();
    if slots == 0 {
        return 0;
    }
    let mut fill = 0.0f64;
    let mut any = false;
    for slot in 0..slots {
        let stack = handler.stack_in_slot(slot);
        if stack.is_empty() {
            continue;
        }
        any = true;
        fill += f64::from(stack.item_count) / f64::from(stack.get_max_stack_size().max(1));
    }
    let avg = fill / slots as f64;
    (avg * 14.0).floor().clamp(0.0, 14.0) as u8 + u8::from(any)
}

/// Create's `ItemVaultItem`: clicking the end face of a `width > 1` vault
/// extends the whole `width x width` cross-section at once.
pub struct ItemVaultItem;

impl ItemMetadata for ItemVaultItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[ITEM_VAULT])
    }
}

impl ItemBehaviour for ItemVaultItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() || player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        let placed_on_state = world.get_block_state_id(&location);
        let Some(axis) = vault_axis(placed_on_state) else {
            return BlockActionResult::Pass;
        };
        if face.to_axis() != axis {
            return BlockActionResult::Pass;
        }
        let Some(vault) = vault_at(&world, &location) else {
            return BlockActionResult::Pass;
        };
        let Some(controller) = vault.controller_be(&world) else {
            return BlockActionResult::Pass;
        };
        let ctrl_state = controller.multi();
        let width = ctrl_state.radius;
        if width <= 1 {
            return BlockActionResult::Pass;
        }

        let clicked_pos = location.offset(face.to_offset());
        let positive_dir = match axis {
            Axis::X => BlockDirection::East,
            Axis::Z | Axis::Y => BlockDirection::South,
        };
        let start_pos = if face == positive_dir.opposite() {
            controller
                .position
                .offset(positive_dir.opposite().to_offset())
        } else {
            let delta = positive_dir.to_offset();
            BlockPos::new(
                controller.position.0.x + delta.x * ctrl_state.length,
                controller.position.0.y + delta.y * ctrl_state.length,
                controller.position.0.z + delta.z * ctrl_state.length,
            )
        };
        let same_slice = match axis {
            Axis::X => start_pos.0.x == clicked_pos.0.x,
            Axis::Z | Axis::Y => start_pos.0.z == clicked_pos.0.z,
        };
        if !same_slice {
            return BlockActionResult::Pass;
        }

        let mut positions = Vec::with_capacity((width * width) as usize);
        for x_off in 0..width {
            for z_off in 0..width {
                let offset_pos = vault_member_pos(start_pos, axis, 0, x_off, z_off);
                if is_vault(world.get_block_state_id(&offset_pos)) {
                    continue;
                }
                if !world.is_in_build_limit(offset_pos)
                    || world.is_in_spawn_protection(player, &offset_pos)
                    || !is_replaceable(&world, &offset_pos)
                {
                    return BlockActionResult::Pass;
                }
                positions.push(offset_pos);
            }
        }
        if positions.is_empty() {
            return BlockActionResult::Pass;
        }
        let creative = player.gamemode.load() == GameMode::Creative;
        if !creative && usize::from(item.item_count) < positions.len() {
            return BlockActionResult::Pass;
        }
        let Some(vault_block) = Block::from_item_id(item.item.id) else {
            return BlockActionResult::Pass;
        };
        let new_state_id = set_props(
            vault_block,
            vault_block.default_state.id,
            &[("axis", axis_name(axis)), ("large", "false")],
        );
        let new_state = BlockState::from_id(new_state_id);
        for pos in &positions {
            for shape in new_state.get_block_collision_shapes_at(pos) {
                if !world.get_entities_at_box(&shape.at_pos(*pos)).is_empty() {
                    return BlockActionResult::Pass;
                }
            }
        }
        for pos in &positions {
            world.set_block_state(pos, new_state_id, BlockFlags::NOTIFY_ALL);
        }
        world.play_sound_fine(
            Sound::BlockNetheriteBlockPlace,
            SoundCategory::Blocks,
            &clicked_pos.to_centered_f64(),
            1.0,
            0.8,
        );
        if !creative {
            item.decrement(positions.len() as u8);
        }
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `ItemVaultBlock`.
pub struct ItemVaultBlock;

impl BlockMetadata for ItemVaultBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ITEM_VAULT])
    }
}

impl BlockBehaviour for ItemVaultBlock {
    /// `ItemVaultBlock.getStateForPlacement`: inherits the axis of a clicked
    /// vault unless sneaking, otherwise follows the player's horizontal axis.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = if args.player.get_entity().is_sneaking() {
            None
        } else {
            let against = args.position.offset(args.direction.to_offset());
            vault_axis(args.world.get_block_state_id(&against))
        }
        .unwrap_or_else(|| {
            args.player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction()
                .to_axis()
        });
        set_props(
            args.block,
            args.block.default_state.id,
            &[("axis", axis_name(axis)), ("large", "false")],
        )
    }

    /// `ItemVaultBlock.onPlace`.
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.notify || Block::from_state_id(args.old_state_id).id == args.block.id {
            return;
        }
        if let Some(vault) = vault_at(args.world, args.position) {
            vault.update_connectivity(args.world);
        }
    }

    /// `ItemVaultBlock.onWrenched`: sneak-wrench dismantles, clicking top or
    /// bottom splits the multiblock and rotates `axis`.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if args.player.get_entity().is_sneaking() {
            return wrench::sneaked(
                args.world,
                args.player,
                args.block,
                args.position,
                args.item_stack,
            );
        }
        if args.hit.face.to_axis() == Axis::Y {
            if let Some(vault) = vault_at(args.world, args.position) {
                split_multi(args.world, &vault);
                vault.remove_controller(args.world);
            }
            let state = args.world.get_block_state_id(args.position);
            let next_axis = match vault_axis(state) {
                Some(Axis::X) => "z",
                _ => "x",
            };
            args.world.set_block_state(
                args.position,
                set_props(
                    args.block,
                    state,
                    &[("axis", next_axis), ("large", "false")],
                ),
                BlockFlags::NOTIFY_ALL,
            );
            wrench::rotate_sound(args.world, args.position);
            return BlockActionResult::SuccessServer;
        }
        BlockActionResult::SuccessServer
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(vault_comparator_output(args.world, args.position))
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::item::Item;

    use super::*;

    #[test]
    fn combined_vault_handler_spans_all_parts_and_nbt_round_trips() {
        let part_a = Arc::new(ItemVaultBlockEntity::new(BlockPos::new(0, 64, 0)));
        let part_b = Arc::new(ItemVaultBlockEntity::new(BlockPos::new(0, 64, 1)));
        part_a.set_dimensions(1, 2);
        let handler = CombinedVaultHandler {
            parts: vec![Arc::clone(&part_a), Arc::clone(&part_b)],
        };
        assert_eq!(handler.slots(), VAULT_CAPACITY * 2);

        // Fill all 20 slots of part_a and spill 5 into part_b slot 0.
        for _ in 0..VAULT_CAPACITY {
            let rest =
                inventory::insert_stacked(&handler, &ItemStack::new(64, &Item::COBBLESTONE), false);
            assert!(rest.is_empty());
        }
        let rest =
            inventory::insert_stacked(&handler, &ItemStack::new(5, &Item::IRON_INGOT), false);
        assert!(rest.is_empty());
        assert_eq!(
            handler.stack_in_slot(VAULT_CAPACITY).item.id,
            Item::IRON_INGOT.id
        );
        assert_eq!(handler.stack_in_slot(VAULT_CAPACITY).item_count, 5);
        assert!(part_a.is_comparator_dirty());
        assert!(part_b.is_comparator_dirty());

        let mut nbt = NbtCompound::new();
        part_a.write_nbt(&mut nbt);
        let reloaded = ItemVaultBlockEntity::read(&nbt, BlockPos::new(0, 64, 0));
        assert_eq!(reloaded.multi().radius, 1);
        assert_eq!(reloaded.multi().length, 2);
        assert_eq!(reloaded.inventory.lock().unwrap()[0].item_count, 64);
    }
}
