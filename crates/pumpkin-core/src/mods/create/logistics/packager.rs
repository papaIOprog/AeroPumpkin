//! Create's packager (`create:packager`) and re-packager (`create:repackager`),
//! ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.packager` and
//! `com.simibubi.create.content.logistics.packager.repackager`.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::frogport;
use super::inventory::{self, Handler, ItemHandler, SlotBuffer, VersionedInventoryTracker};
use super::package::{self, BigItemStack, OrderData};
use super::stock_link::{self, InventorySummary, PackagingRequest, RequestType};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::entities::sign::SignBlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, PathComputationType, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::logistics::storage::CreativeCrateBlockEntity;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

pub const PACKAGER: &str = "create:packager";
pub const REPACKAGER: &str = "create:repackager";

/// `PackagerBlockEntity.CYCLE`: 20 ticks for pack/unpack tray animation.
const CYCLE: i32 = 20;
/// `PackagerBlockEntity.activate` button debounce cooldown (40 ticks).
const BUTTON_COOLDOWN: i32 = 40;
/// `SmartBlockEntity.lazyTickRate` default (10 ticks).
const LAZY_TICK_RATE: i32 = 10;
const DEPOT_PLOP_SOUND: &str = "create:depot_plop";
const STOCK_LINK_SOUND: &str = "create:stock_link";

/// `Item.canFitInsideContainerItems`: shulker boxes, bundles and Create's
/// packages do not.
fn can_fit_inside_container_items(stack: &ItemStack) -> bool {
    !package::is_package(stack)
        && !is_item(stack, "minecraft:bundle")
        && !Block::from_item_id(stack.item.id)
            .is_some_and(|block| block.name.ends_with("shulker_box"))
}

/// `PackageRepackageHelper`: collects the fragments of one package order and
/// merges them back into whole packages.
#[derive(Default)]
struct PackageRepackageHelper {
    collected_packages: HashMap<i32, Vec<ItemStack>>,
}

impl PackageRepackageHelper {
    /// `addPackageFragment`: the order a completed order was collected for.
    fn add_package_fragment(&mut self, box_stack: &ItemStack) -> i32 {
        let Some(data) = package::get_order_data(box_stack) else {
            return -1;
        };
        if data.order_id == -1 {
            return -1;
        }
        self.collected_packages
            .entry(data.order_id)
            .or_default()
            .push(box_stack.clone());
        if !self.is_order_complete(data.order_id) {
            return -1;
        }
        data.order_id
    }

    /// `isOrderComplete`: every link's fragments are there, in order, up to
    /// the one marked final, and the last link is the final one.
    fn is_order_complete(&self, order_id: i32) -> bool {
        let Some(boxes) = self.collected_packages.get(&order_id) else {
            return false;
        };
        let mut final_link_reached = false;
        'links: for link_counter in 0..1000 {
            if final_link_reached {
                break;
            }
            'packages: for package_counter in 0..1000 {
                for box_stack in boxes {
                    let Some(data) = package::get_order_data(box_stack) else {
                        continue;
                    };
                    if link_counter != data.link_index {
                        continue;
                    }
                    if package_counter != data.fragment_index {
                        continue;
                    }
                    final_link_reached = data.is_final_link;
                    if data.is_final {
                        continue 'links;
                    }
                    continue 'packages;
                }
                return false;
            }
        }
        true
    }

    /// `repack`: merges the collected fragments of `order_id` into as few
    /// packages as the contents fill, addressed like the fragments.
    #[expect(clippy::too_many_lines)]
    fn repack(&self, order_id: i32) -> Vec<(ItemStack, i32)> {
        let mut exporting: Vec<(ItemStack, i32)> = Vec::new();
        let mut address = String::new();
        let mut order_context: Option<NbtCompound> = None;
        let mut summary = InventorySummary::default();

        for box_stack in &self.collected_packages[&order_id] {
            address = package::get_address(box_stack);
            if let Some(context) =
                package::get_order_data(box_stack).and_then(|data| data.order_context)
                && !package::order_is_empty(&context)
            {
                order_context = Some(context);
            }
            for stack in package::get_contents(box_stack) {
                summary.add(&stack, i32::from(stack.item_count));
            }
        }

        let mut ordered_stacks: Vec<BigItemStack> = Vec::new();
        if let Some(context) = &order_context {
            let split = repack_based_on_recipes(&mut summary, context);
            if split.is_empty() {
                ordered_stacks = package::read_big_stacks(context, "ordered_stacks");
            }
            exporting.extend(split);
        }

        let mut all_items = summary.stacks();
        let mut output_slots: Vec<ItemStack> = Vec::new();

        'repack: loop {
            all_items.retain(|entry| entry.count != 0);
            if all_items.is_empty() {
                break;
            }
            let mut targeted_entry = (!ordered_stacks.is_empty()).then(|| ordered_stacks.remove(0));
            'item_search: for entry in &mut all_items {
                let mut target_amount = entry.count;
                if target_amount == 0 {
                    continue;
                }
                if let Some(targeted) = &targeted_entry {
                    target_amount = targeted.count;
                    if !entry.stack.are_items_and_components_equal(&targeted.stack) {
                        continue;
                    }
                }

                while target_amount > 0 {
                    let removed_amount = target_amount
                        .min(i32::from(entry.stack.get_max_stack_size()))
                        .min(entry.count);
                    if removed_amount == 0 {
                        continue 'item_search;
                    }

                    output_slots.push(entry.stack.copy_with_count(removed_amount as u8));
                    target_amount -= removed_amount;
                    if let Some(targeted) = targeted_entry.as_mut() {
                        targeted.count = target_amount;
                    }
                    entry.count -= removed_amount;
                }

                continue 'repack;
            }
            break;
        }

        let mut target = vec![ItemStack::EMPTY.clone(); package::PACKAGE_SLOTS];
        let mut current_slot = 0usize;
        for item in output_slots {
            target[current_slot] = item;
            current_slot += 1;
            if current_slot < package::PACKAGE_SLOTS {
                continue;
            }
            exporting.push((package::containing(&target), 1));
            target = vec![ItemStack::EMPTY.clone(); package::PACKAGE_SLOTS];
            current_slot = 0;
        }
        if target.iter().any(|stack| !stack.is_empty()) {
            exporting.push((package::containing(&target), 1));
        }

        for (box_stack, _) in &mut exporting {
            package::set_address(box_stack, &address);
        }
        let last = exporting.len().saturating_sub(1);
        for (index, (box_stack, _)) in exporting.iter_mut().enumerate() {
            let outbound_context = if index == last {
                order_context.clone()
            } else {
                None
            };
            if package::get_order_data(box_stack).is_none_or(|data| data.order_id == -1) {
                package::set_order(
                    box_stack,
                    &OrderData {
                        order_id,
                        link_index: 0,
                        is_final_link: true,
                        fragment_index: 0,
                        is_final: true,
                        order_context: outbound_context,
                    },
                );
            }
        }
        exporting
    }
}

/// `repackBasedOnRecipes`: packages holding one craft's ingredients each, for
/// an order that came from crafting requests; how many of each can be made.
fn repack_based_on_recipes(
    summary: &mut InventorySummary,
    order: &NbtCompound,
) -> Vec<(ItemStack, i32)> {
    let Some(crafts) = order
        .get_list("ordered_crafts")
        .filter(|crafts| !crafts.is_empty())
    else {
        return Vec::new();
    };
    let mut packages = Vec::new();
    for craft in crafts {
        let Some(craft) = craft.extract_compound() else {
            continue;
        };
        let pattern = package::read_big_stacks(craft, "pattern");
        let mut packages_to_create = 0;
        'crafts: for _ in 0..craft.get_int("count").unwrap_or(0).max(0) {
            for required in &pattern {
                if required.stack.is_empty() {
                    continue;
                }
                if summary.get_count_of(&required.stack) <= 0 {
                    break 'crafts;
                }
                summary.add(&required.stack, -1);
            }
            packages_to_create += 1;
        }

        let mut slots = vec![ItemStack::EMPTY.clone(); package::PACKAGE_SLOTS];
        for (slot, required) in pattern.iter().take(package::PACKAGE_SLOTS).enumerate() {
            slots[slot] = required.stack.copy_with_count(1);
        }
        let mut box_stack = package::containing(&slots);
        package::set_order(
            &mut box_stack,
            &OrderData {
                order_id: rand::random::<i32>(),
                link_index: 0,
                is_final_link: true,
                fragment_index: 0,
                is_final: true,
                order_context: Some(package::single_recipe_context(&pattern)),
            },
        );
        packages.push((box_stack, packages_to_create));
    }
    packages
}

struct PackagerState {
    redstone_powered: bool,
    button_cooldown: i32,
    sign_based_address: String,
    computer_address: String,
    has_computer_address: bool,
    held_box: ItemStack,
    previously_unwrapped: ItemStack,
    /// `queuedExitingPackages`: packages made while the tray was busy.
    queued_exiting: VecDeque<(ItemStack, i32)>,
    animation_ticks: i32,
    animation_inward: bool,
    /// `availableItems`: the target inventory's stock, while it is unchanged.
    available: Option<InventorySummary>,
    repackage: PackageRepackageHelper,
}

impl Default for PackagerState {
    fn default() -> Self {
        Self {
            redstone_powered: false,
            button_cooldown: 0,
            sign_based_address: String::new(),
            computer_address: String::new(),
            has_computer_address: false,
            held_box: ItemStack::EMPTY.clone(),
            previously_unwrapped: ItemStack::EMPTY.clone(),
            queued_exiting: VecDeque::new(),
            animation_ticks: 0,
            animation_inward: true,
            available: None,
            repackage: PackageRepackageHelper::default(),
        }
    }
}

/// Create's `PackagerBlockEntity`, which the re-packager's extends.
pub struct PackagerBlockEntity {
    position: BlockPos,
    repackager: bool,
    state: Mutex<PackagerState>,
    /// `invVersionTracker`: whether the target inventory changed since the
    /// last stock check.
    stock_tracker: VersionedInventoryTracker,
    lazy_counter: AtomicI32,
    changed: AtomicBool,
    comparator_dirty: AtomicBool,
}

impl PackagerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos, repackager: bool) -> Self {
        Self {
            position,
            repackager,
            state: Mutex::new(PackagerState::default()),
            stock_tracker: VersionedInventoryTracker::default(),
            lazy_counter: AtomicI32::new(LAZY_TICK_RATE - 1),
            changed: AtomicBool::new(false),
            comparator_dirty: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos, repackager: bool) -> Self {
        let be = Self::new(position, repackager);
        let mut state = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.redstone_powered = nbt.get_bool("Active").unwrap_or(false);
        state.animation_inward = nbt.get_bool("AnimationInward").unwrap_or(false);
        state.animation_ticks = nbt.get_int("AnimationTicks").unwrap_or(0);
        nbt.get_string("SignAddress")
            .unwrap_or("")
            .clone_into(&mut state.sign_based_address);
        nbt.get_string("ComputerAddress")
            .unwrap_or("")
            .clone_into(&mut state.computer_address);
        state.has_computer_address = nbt.get_bool("HasComputerAddress").unwrap_or(false);
        state.held_box = nbt
            .get_compound("HeldBox")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        state.previously_unwrapped = nbt
            .get_compound("InsertedBox")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        if let Some(queued) = nbt.get_list("QueuedExitingPackages") {
            for tag in queued {
                if let Some(big) = tag.extract_compound()
                    && let Some(stack) = big
                        .get_compound("item_stack")
                        .and_then(ItemStack::read_item_stack)
                    && !stack.is_empty()
                {
                    let count = big.get_int("count").unwrap_or(0);
                    if count > 0 {
                        state.queued_exiting.push_back((stack, count));
                    }
                }
            }
        }
        drop(state);
        be
    }

    #[must_use]
    pub const fn is_repackager(&self) -> bool {
        self.repackager
    }

    fn facing(&self, world: &World) -> BlockDirection {
        mods::state_prop(world.get_block_state_id(&self.position), "facing")
            .and_then(crate::mods::create::contraption::direction)
            .unwrap_or(BlockDirection::Up)
    }

    fn target_inventory_pos(&self, world: &World) -> BlockPos {
        self.position
            .offset(self.facing(world).opposite().to_offset())
    }

    /// The inventory attached behind this packager, if there is one and it is
    /// not another packager's tray.
    fn target_handler(&self, world: &Arc<World>) -> Option<Handler> {
        let target = self.target_inventory_pos(world);
        if packager_at(world, &target).is_some() {
            return None;
        }
        inventory::handler_at(world, &target)
    }

    /// What tells this packager's inventory apart from another's
    /// (`InventoryIdentifier`), or `None` without an inventory.
    #[must_use]
    pub fn target_inventory_key(&self, world: &Arc<World>) -> Option<inventory::InventoryKey> {
        self.target_handler(world)?;
        inventory::inventory_key(world, &self.target_inventory_pos(world))
    }

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        self.comparator_dirty.store(true, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `PackagerBlockEntity.updateSignAddress`: the text of a sign next to
    /// the packager, for the packages it makes.
    fn update_sign_address(&self, world: &World) {
        let mut address = String::new();
        for dir in BlockDirection::all() {
            let pos = self.position.offset(dir.to_offset());
            if let Some(sign_text) = read_sign_address(world, &pos)
                && !sign_text.trim().is_empty()
            {
                address = sign_text;
            }
        }
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sign_based_address = address;
    }

    /// `getAvailableItems`: what the attached inventory holds, as long as it
    /// stays the same.
    #[must_use]
    pub fn get_available_items(&self, world: &Arc<World>) -> InventorySummary {
        let Some(handler) = self.target_handler(world) else {
            return InventorySummary::default();
        };
        let target = self.target_inventory_pos(world);
        let cached = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .available
                .as_ref()
                .filter(|_| self.stock_tracker.still_waiting(handler.as_ref(), target))
                .cloned()
        };
        if let Some(cached) = cached {
            return cached;
        }
        let mut summary = InventorySummary::default();
        let creative = world.get_block_entity(&target).is_some_and(|entity| {
            inventory::downcast_block_entity::<CreativeCrateBlockEntity>(&entity).is_some()
        });
        if creative {
            summary.add(&handler.stack_in_slot(0), BigItemStack::INF);
        } else {
            for slot in 0..handler.slots() {
                let stack = handler.stack_in_slot(slot);
                summary.add(&stack, i32::from(stack.item_count));
            }
        }
        self.stock_tracker
            .await_new_version(handler.as_ref(), target);
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .available = Some(summary.clone());
        summary
    }

    /// `triggerStockCheck`.
    pub fn trigger_stock_check(&self, world: &Arc<World>) {
        let _ = self.get_available_items(world);
    }

    /// `getLinkPos`: the stock link mounted on this packager.
    #[must_use]
    pub fn link_pos(&self, world: &World) -> Option<BlockPos> {
        for dir in BlockDirection::all() {
            let link_pos = self.position.offset(dir.to_offset());
            let link_state = world.get_block_state_id(&link_pos);
            if stock_link::connected_direction(link_state) == Some(dir) {
                return Some(link_pos);
            }
        }
        None
    }

    /// `recheckIfLinksPresent`: a packager shows in its `linked` state
    /// whether a stock link is mounted on it.
    pub fn recheck_if_links_present(&self, world: &Arc<World>) {
        if self.repackager {
            return;
        }
        let state = world.get_block_state_id(&self.position);
        let linked = mods::state_prop(state, "linked") == Some("true");
        let should_be = self.link_pos(world).is_some();
        if linked == should_be {
            return;
        }
        world.set_block_state(
            &self.position,
            set_props(
                Block::from_state_id(state),
                state,
                &[("linked", bool_str(should_be))],
            ),
            BlockFlags::NOTIFY_ALL,
        );
    }

    /// `flashLink`.
    pub fn flash_link(&self, world: &Arc<World>) {
        if let Some(link_pos) = self.link_pos(world) {
            stock_link::send_wifi_effect(world, link_pos);
            play_named_sound(
                world,
                STOCK_LINK_SOUND,
                SoundCategory::Blocks,
                &link_pos.to_centered_f64(),
                0.75,
                1.25,
                None,
            );
        }
    }

    /// `isTooBusyFor`: the queue of packages waiting for the tray.
    #[must_use]
    pub fn is_too_busy_for(&self, req_type: RequestType) -> bool {
        let max = match req_type {
            RequestType::Player => 50,
            RequestType::Redstone => 20,
            RequestType::Restock => 10,
        };
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .queued_exiting
            .len()
            >= max
    }

    /// `PackagerBlockEntity.activate`: triggered on redstone rising edge.
    pub fn activate(&self, world: &Arc<World>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .redstone_powered = true;
        self.changed.store(true, Ordering::Relaxed);
        self.recheck_if_links_present(world);
        if !self.redstone_mode_active(world) {
            return;
        }
        self.update_sign_address(world);
        self.attempt_to_send(world, None);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.button_cooldown <= 0 {
            state.button_cooldown = BUTTON_COOLDOWN;
        }
    }

    /// `redstoneModeActive`: a packager linked to a stock network only sends
    /// on requests.
    fn redstone_mode_active(&self, world: &Arc<World>) -> bool {
        self.repackager
            || mods::state_prop(world.get_block_state_id(&self.position), "linked") != Some("true")
    }

    /// `attemptToSend`: packs what the attached inventory holds, all of it
    /// or the queued `requests`, into a package.
    pub fn attempt_to_send(&self, world: &Arc<World>, requests: Option<Vec<PackagingRequest>>) {
        let mut queue: VecDeque<PackagingRequest> =
            requests.map_or_else(VecDeque::new, VecDeque::from);
        if self.repackager {
            self.attempt_to_repackage_from(world);
            return;
        }
        let has_requests = !queue.is_empty();
        self.pack(world, &mut queue, has_requests);
    }

    /// `LogisticsManager.performPackageRequests` for one packager: boxes are
    /// made until the requests are used up or the tray's queue is busy.
    pub fn attempt_to_send_requests(
        &self,
        world: &Arc<World>,
        requests: &mut Vec<PackagingRequest>,
    ) {
        let mut queue: VecDeque<PackagingRequest> = std::mem::take(requests).into();
        for _ in 0..stock_link::MAX_BOXES_PER_BROADCAST {
            if queue.is_empty() {
                break;
            }
            self.pack(world, &mut queue, true);
        }
        self.trigger_stock_check(world);
    }

    /// `PackagerBlockEntity.attemptToSend`.
    #[expect(clippy::too_many_lines)]
    fn pack(
        &self,
        world: &Arc<World>,
        queue: &mut VecDeque<PackagingRequest>,
        request_queue: bool,
    ) {
        if !request_queue {
            let busy = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                !state.held_box.is_empty()
                    || state.animation_ticks != 0
                    || state.button_cooldown > 0
            };
            if busy {
                return;
            }
        }
        if request_queue && queue.is_empty() {
            return;
        }
        let Some(target) = self.target_handler(world) else {
            return;
        };
        let sign_address = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.sign_based_address.clone()
        };

        let mut any_item_present = false;
        let extracted_items = SlotBuffer::new(package::PACKAGE_SLOTS);
        let mut extracted_package: Option<ItemStack> = None;
        let mut fixed_address: Option<String> = None;
        let (mut fixed_order_id, mut link_index_in_order, mut final_link_in_order) = (0, 0, false);
        let (mut package_index_at_link, mut final_package_at_link) = (0, false);
        let mut order_context = queue.front().and_then(|next| {
            fixed_address = Some(next.address.clone());
            fixed_order_id = next.order_id;
            link_index_in_order = next.link_index;
            final_link_in_order = next.is_final_link.load(Ordering::Relaxed);
            package_index_at_link = next.package_counter.fetch_add(1, Ordering::Relaxed);
            next.context.clone()
        });

        'outer: for _ in 0..package::PACKAGE_SLOTS {
            let mut continue_packing = true;
            while continue_packing {
                continue_packing = false;
                for slot in 0..target.slots() {
                    let initial_count = queue.front().map_or(64, |next| next.count.min(64) as u8);
                    let extracted = target.extract(slot, initial_count, true);
                    if extracted.is_empty() {
                        continue;
                    }
                    if let Some(next) = queue.front()
                        && !extracted.are_items_and_components_equal(&next.item)
                    {
                        continue;
                    }
                    let bulky = !can_fit_inside_container_items(&extracted);
                    if bulky && any_item_present {
                        continue;
                    }
                    any_item_present = true;
                    let leftovers =
                        inventory::insert_stacked(&extracted_items, &extracted, false).item_count;
                    let transferred = extracted.item_count.saturating_sub(leftovers);
                    target.extract(slot, transferred, false);
                    if package::is_package(&extracted) {
                        extracted_package = Some(extracted);
                    }
                    if !request_queue {
                        if bulky {
                            break 'outer;
                        }
                        continue;
                    }

                    let Some(mut next) = queue.pop_front() else {
                        break 'outer;
                    };
                    next.count -= i32::from(transferred);
                    if next.count != 0 {
                        queue.push_front(next);
                        if bulky {
                            break 'outer;
                        }
                        continue;
                    }
                    final_package_at_link = true;
                    let previous_count = next.package_counter.load(Ordering::Relaxed);
                    let Some(follow_up) = queue.front() else {
                        break 'outer;
                    };
                    if fixed_address.as_ref() != Some(&follow_up.address)
                        || fixed_order_id != follow_up.order_id
                    {
                        break 'outer;
                    }
                    follow_up
                        .package_counter
                        .store(previous_count, Ordering::Relaxed);
                    final_package_at_link = false;
                    continue_packing = true;
                    if let Some(context) = &follow_up.context {
                        order_context = Some(context.clone());
                    }
                    if bulky {
                        break 'outer;
                    }
                    break;
                }
            }
        }

        if !any_item_present {
            if request_queue {
                let _ = queue.pop_front();
            }
            return;
        }

        let mut created_box =
            extracted_package.unwrap_or_else(|| package::containing(&extracted_items.stacks()));
        package::clear_address(&mut created_box);
        if let Some(address) = &fixed_address {
            package::set_address(&mut created_box, address);
        }
        if request_queue {
            package::set_order(
                &mut created_box,
                &OrderData {
                    order_id: fixed_order_id,
                    link_index: link_index_in_order,
                    is_final_link: final_link_in_order,
                    fragment_index: package_index_at_link,
                    is_final: final_package_at_link,
                    order_context,
                },
            );
        } else if !sign_address.trim().is_empty() {
            package::set_address(&mut created_box, &sign_address);
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.held_box.is_empty() || state.animation_ticks != 0 {
            state.queued_exiting.push_back((created_box, 1));
            drop(state);
            self.sync(world);
            return;
        }
        state.held_box = created_box;
        state.animation_inward = false;
        state.animation_ticks = CYCLE;
        drop(state);
        self.trigger_stock_check(world);
        self.sync(world);
    }

    /// `RepackagerBlockEntity.attemptToSend`.
    fn attempt_to_repackage_from(&self, world: &Arc<World>) {
        let busy = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !state.held_box.is_empty()
                || state.animation_ticks != 0
                || state.button_cooldown > 0
                || !state.queued_exiting.is_empty()
        };
        if busy {
            return;
        }
        let Some(target) = self.target_handler(world) else {
            return;
        };
        if !self.attempt_to_repackage(world, &target) {
            return;
        }
        self.update_sign_address(world);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let address = state.sign_based_address.clone();
        if !state.held_box.is_empty() && !address.trim().is_empty() {
            package::set_address(&mut state.held_box, &address);
        }
    }

    /// `RepackagerBlockEntity.attemptToRepackage`: pushes a plain package on,
    /// or collects the fragments of one order in the inventory and queues the
    /// packages they were merged into. Whether a package is on its way out.
    fn attempt_to_repackage(&self, world: &Arc<World>, target: &Handler) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.repackage = PackageRepackageHelper::default();
        let mut completed_order_id = -1;
        let mut plain: Option<(usize, ItemStack)> = None;
        for slot in 0..target.slots() {
            let extracted = target.extract(slot, 1, true);
            if extracted.is_empty() || !package::is_package(&extracted) {
                continue;
            }
            if !package::has_order_data(&extracted) {
                plain = Some((slot, extracted));
                break;
            }
            completed_order_id = state.repackage.add_package_fragment(&extracted);
            if completed_order_id != -1 {
                break;
            }
        }

        if let Some((slot, extracted)) = plain {
            target.extract(slot, 1, false);
            state.held_box = extracted;
            state.animation_inward = false;
            state.animation_ticks = CYCLE;
            drop(state);
            self.sync(world);
            return true;
        }
        if completed_order_id == -1 {
            return false;
        }

        let boxes_to_export = state.repackage.repack(completed_order_id);
        for slot in 0..target.slots() {
            let extracted = target.extract(slot, 1, true);
            if extracted.is_empty() || !package::is_package(&extracted) {
                continue;
            }
            if package::get_order_data(&extracted)
                .is_none_or(|data| data.order_id != completed_order_id)
            {
                continue;
            }
            target.extract(slot, 1, false);
        }
        if boxes_to_export.is_empty() {
            return false;
        }
        state.queued_exiting.extend(boxes_to_export);
        drop(state);
        self.sync(world);
        true
    }

    /// `PackagerBlockEntity.unwrapBox` and the re-packager's: unpacks
    /// `box_stack` into the inventory attached behind this block.
    pub fn unwrap_box(&self, world: &Arc<World>, box_stack: &ItemStack, simulate: bool) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.animation_ticks > 0 {
            return false;
        }
        let Some(target) = self.target_handler(world) else {
            return false;
        };

        if self.repackager {
            // The re-packager passes the unopened package on into the inventory.
            let creative = world
                .get_block_entity(&self.target_inventory_pos(world))
                .is_some_and(|entity| {
                    inventory::downcast_block_entity::<CreativeCrateBlockEntity>(&entity).is_some()
                });
            let mut any_space = false;
            for slot in 0..target.slots() {
                if target.insert(slot, box_stack, simulate).is_empty() {
                    any_space = true;
                    break;
                }
            }
            if !creative && !any_space {
                return false;
            }
            if simulate {
                return true;
            }
            state.previously_unwrapped = box_stack.clone();
            state.animation_inward = true;
            state.animation_ticks = CYCLE;
            drop(state);
            self.sync(world);
            return true;
        }

        let items = package::get_contents(box_stack);
        if items.is_empty() {
            if simulate {
                return true;
            }
            state.previously_unwrapped = box_stack.clone();
            state.animation_inward = true;
            state.animation_ticks = CYCLE;
            drop(state);
            self.sync(world);
            return true;
        }
        if !can_fit_all(target.as_ref(), &items) {
            return false;
        }
        if simulate {
            return true;
        }
        for stack in &items {
            let _ = inventory::insert_stacked(target.as_ref(), stack, false);
        }
        state.previously_unwrapped = box_stack.clone();
        state.animation_inward = true;
        state.animation_ticks = CYCLE;
        drop(state);
        self.sync(world);
        true
    }

    fn write_data(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Active", state.redstone_powered);
        nbt.put_bool("AnimationInward", state.animation_inward);
        nbt.put_int("AnimationTicks", state.animation_ticks);
        nbt.put_string("SignAddress", state.sign_based_address.clone());
        nbt.put_string("ComputerAddress", state.computer_address.clone());
        nbt.put_bool("HasComputerAddress", state.has_computer_address);
        let mut held_nbt = NbtCompound::new();
        if !state.held_box.is_empty() {
            state.held_box.write_item_stack(&mut held_nbt);
        }
        nbt.put_compound("HeldBox", held_nbt);
        let mut inserted_nbt = NbtCompound::new();
        if !state.previously_unwrapped.is_empty() {
            state
                .previously_unwrapped
                .write_item_stack(&mut inserted_nbt);
        }
        nbt.put_compound("InsertedBox", inserted_nbt);
        if client_packet {
            return;
        }
        let queued: Vec<NbtTag> = state
            .queued_exiting
            .iter()
            .map(|(stack, count)| {
                let mut big = NbtCompound::new();
                let mut stack_nbt = NbtCompound::new();
                if !stack.is_empty() {
                    stack.write_item_stack(&mut stack_nbt);
                }
                big.put_compound("item_stack", stack_nbt);
                big.put_int("count", *count);
                NbtTag::Compound(big)
            })
            .collect();
        nbt.put_list("QueuedExitingPackages", queued);
    }

    /// Creates a `PackagerHandler` (`PackagerItemHandler`) bound to `world`.
    pub(crate) fn item_handler(self: &Arc<Self>, world: &Arc<World>) -> Handler {
        Arc::new(PackagerHandler {
            world: Arc::clone(world),
            packager: Arc::clone(self),
        })
    }
}

/// Simulates inserting all `items` into a snapshot of `target` so a package of
/// several stacks is only accepted when every stack fits.
fn can_fit_all(target: &dyn ItemHandler, items: &[ItemStack]) -> bool {
    let snapshot = SlotBuffer::new(target.slots());
    for slot in 0..target.slots() {
        snapshot.set_stack(slot, target.stack_in_slot(slot));
    }
    for stack in items {
        if stack.is_empty() {
            continue;
        }
        if !inventory::insert_stacked(&snapshot, stack, false).is_empty() {
            return false;
        }
    }
    true
}

fn read_sign_address(world: &World, pos: &BlockPos) -> Option<String> {
    let entity = world.get_block_entity(pos)?;
    let sign = entity.as_any().downcast_ref::<SignBlockEntity>()?;
    for text in [&sign.front_text, &sign.back_text] {
        let mut combined = String::new();
        for line in text.get_messages(false) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(trimmed);
            }
        }
        if !combined.is_empty() {
            return Some(combined);
        }
    }
    None
}

/// `PackagerItemHandler`: 1-slot handler exposing `heldBox` for extraction and
/// unwrapping incoming packages on insert.
struct PackagerHandler {
    world: Arc<World>,
    packager: Arc<PackagerBlockEntity>,
}

impl ItemHandler for PackagerHandler {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, _slot: usize) -> ItemStack {
        self.packager
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held_box
            .clone()
    }

    fn insert(&self, _slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if !package::is_package(stack) {
            return stack.clone();
        }
        let busy = {
            let state = self
                .packager
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !state.held_box.is_empty() || !state.queued_exiting.is_empty()
        };
        if busy || !self.packager.unwrap_box(&self.world, stack, true) {
            return stack.clone();
        }
        if !simulate {
            self.packager.unwrap_box(&self.world, stack, false);
            self.packager.trigger_stock_check(&self.world);
        }
        stack.copy_with_count(stack.item_count - 1)
    }

    fn extract(&self, _slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let mut state = self
            .packager
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.animation_ticks != 0 || state.held_box.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        if simulate {
            return state.held_box.clone();
        }
        let taken = std::mem::replace(&mut state.held_box, ItemStack::EMPTY.clone());
        drop(state);
        self.packager.sync(&self.world);
        taken
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        1
    }

    fn is_item_valid(&self, _slot: usize, stack: &ItemStack) -> bool {
        package::is_package(stack)
    }
}

impl BlockEntity for PackagerBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }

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
            self.recheck_if_links_present(world);
            let powered = mods::state_prop(world.get_block_state_id(&self.position), "powered")
                == Some("true");
            let should_try = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.redstone_powered && {
                    // Vanilla reads the block's power here and still sends
                    // once more with the flag it had.
                    state.redstone_powered = powered;
                    true
                }
            };
            if should_try && self.redstone_mode_active(world) {
                self.update_sign_address(world);
                self.attempt_to_send(world, None);
            }
        }

        let (wake, sync_now) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.button_cooldown > 0 {
                state.button_cooldown -= 1;
            }
            if state.animation_ticks == 0 {
                state.previously_unwrapped = ItemStack::EMPTY.clone();
                if state.held_box.is_empty()
                    && let Some((next_box, count)) = state.queued_exiting.pop_front()
                {
                    if count > 1 {
                        state
                            .queued_exiting
                            .push_front((next_box.clone(), count - 1));
                    }
                    state.held_box = next_box;
                    state.animation_inward = false;
                    state.animation_ticks = CYCLE;
                    (false, true)
                } else {
                    (false, false)
                }
            } else {
                state.animation_ticks -= 1;
                (state.animation_ticks == 0, false)
            }
        };
        if sync_now {
            self.sync(world);
        }
        if wake {
            self.comparator_dirty.store(true, Ordering::Relaxed);
            frogport::wake_frogport_above(world, &self.position);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position, false)
    }

    fn resource_location(&self) -> &'static str {
        if self.repackager {
            REPACKAGER
        } else {
            PACKAGER
        }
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
        let at = position.to_centered_f64();
        let (held, queued) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                std::mem::replace(&mut state.held_box, ItemStack::EMPTY.clone()),
                std::mem::take(&mut state.queued_exiting),
            )
        };
        if !held.is_empty() {
            world.drop_stack_at(at, Vector3::default(), held);
        }
        for (stack, count) in queued {
            for _ in 0..count.max(1) {
                world.drop_stack_at(at, Vector3::default(), stack.clone());
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The packager or re-packager block entity at `position`.
#[must_use]
pub fn packager_at(world: &World, position: &BlockPos) -> Option<Arc<PackagerBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

fn take_held_box(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
) -> BlockActionResult {
    let Some(be) = packager_at(world, position) else {
        return BlockActionResult::Pass;
    };
    let taken = {
        let mut state = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.held_box.is_empty() || state.animation_ticks > 0 {
            return BlockActionResult::Success;
        }
        std::mem::replace(&mut state.held_box, ItemStack::EMPTY.clone())
    };
    offer_or_drop_stack(player.as_ref(), taken);
    world.play_sound_fine(
        Sound::EntityItemPickup,
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        0.2,
        1.0,
    );
    be.sync(world);
    BlockActionResult::Success
}

/// Create's `PackagerBlock`, also the re-packager's.
pub struct PackagerBlock;

impl BlockMetadata for PackagerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PACKAGER, REPACKAGER])
    }
}

impl BlockBehaviour for PackagerBlock {
    /// `PackagerBlock.getStateForPlacement`: faces away from an adjacent
    /// inventory block if one is nearby.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut preferred = None;
        for looking in args.player.get_entity().get_entity_facing_order() {
            let face = looking.to_block_direction();
            let adj = args.position.offset(face.to_offset());
            if packager_at(args.world, &adj).is_some() {
                continue;
            }
            if inventory::has_handler_at(args.world, &adj) {
                preferred = Some(face.opposite());
                break;
            }
        }
        let facing = preferred.unwrap_or_else(|| {
            let looking =
                args.player.get_entity().get_entity_facing_order()[0].to_block_direction();
            if args.player.get_entity().is_sneaking() {
                looking
            } else {
                looking.opposite()
            }
        });
        let powered = block_receives_redstone_power(args.world, args.position);
        let mut props = vec![
            ("facing", direction_name(facing)),
            ("powered", bool_str(powered)),
        ];
        if args.block.name == PACKAGER {
            props.push(("linked", "false"));
        }
        set_props(args.block, args.block.default_state.id, &props)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if let Some(be) = packager_at(args.world, args.position) {
            be.recheck_if_links_present(args.world);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let previously_powered = mods::state_prop(state, "powered") == Some("true");
        let now_powered = block_receives_redstone_power(args.world, args.position);
        if previously_powered != now_powered {
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("powered", bool_str(now_powered))]),
                BlockFlags::NOTIFY_LISTENERS,
            );
        }
        if !previously_powered && let Some(be) = packager_at(args.world, args.position) {
            be.activate(args.world);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        take_held_box(args.world, args.position, args.player)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let state = args.world.get_block_state_id(args.position);
        // A stock link is placed on an unlinked packager; frogports and
        // factory gauges pass through to their item placement on any packager.
        if frogport::is_frogport_item(args.item_stack)
            || crate::mods::is_item(args.item_stack, "create:factory_gauge")
            || (crate::mods::is_item(args.item_stack, stock_link::STOCK_LINK)
                && mods::state_prop(state, "linked") != Some("true"))
        {
            return BlockActionResult::Pass;
        }
        let Some(be) = packager_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let (is_empty, anim) = {
            let state = be
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.held_box.is_empty(), state.animation_ticks)
        };
        if is_empty {
            if anim > 0 || !package::is_package(args.item_stack) {
                return BlockActionResult::Success;
            }
            if !be.unwrap_box(args.world, args.item_stack, true) {
                return BlockActionResult::Success;
            }
            let _ = be.unwrap_box(args.world, args.item_stack, false);
            be.trigger_stock_check(args.world);
            let hand = if matches!(args.equipment_slot, EquipmentSlot::OffHand(_)) {
                Hand::Left
            } else {
                Hand::Right
            };
            let mut rest = args.item_stack.clone();
            rest.decrement(1);
            let inventory = args.player.inventory();
            let slot_index = match hand {
                Hand::Right => inventory.get_selected_slot() as usize,
                Hand::Left => PlayerInventory::OFF_HAND_SLOT,
            };
            args.player.sync_hand_slot(slot_index, rest.clone());
            inventory.set_stack_in_hand(hand, rest);
            play_named_sound(
                args.world,
                DEPOT_PLOP_SOUND,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
                None,
            );
            return BlockActionResult::Success;
        }
        take_held_box(args.world, args.position, args.player)
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let be = packager_at(args.world, args.position)?;
        let state = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let empty = state.held_box.is_empty() && state.animation_ticks == 0;
        Some(if empty { 0 } else { 15 })
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::item::Item;

    use super::*;

    fn package_of(stacks: &[(&'static Item, u8)], order: &OrderData) -> ItemStack {
        crate::mods::profile::tests::install_test_profile();
        let items: Vec<ItemStack> = stacks
            .iter()
            .map(|(item, count)| ItemStack::new(*count, item))
            .collect();
        let mut box_stack = package::containing(&items);
        package::set_address(&mut box_stack, "depot");
        package::set_order(&mut box_stack, order);
        box_stack
    }

    fn order(
        order_id: i32,
        link: i32,
        fragment: i32,
        is_final: bool,
        final_link: bool,
    ) -> OrderData {
        OrderData {
            order_id,
            link_index: link,
            is_final_link: final_link,
            fragment_index: fragment,
            is_final,
            order_context: None,
        }
    }

    #[test]
    fn fragments_are_repacked_once_every_link_and_fragment_is_there() {
        let mut helper = PackageRepackageHelper::default();
        let iron = &Item::IRON_INGOT;
        let gold = &Item::GOLD_INGOT;
        // Order 7 came over two links: link 0 with two fragments,
        // link 1 with one fragment that closes the order.
        let first = package_of(&[(iron, 32)], &order(7, 0, 0, false, false));
        let second = package_of(&[(iron, 32)], &order(7, 0, 1, true, false));
        let last = package_of(&[(gold, 5)], &order(7, 1, 0, true, true));

        assert_eq!(helper.add_package_fragment(&first), -1);
        assert_eq!(helper.add_package_fragment(&second), -1);
        assert_eq!(helper.add_package_fragment(&last), 7);

        let exported = helper.repack(7);
        assert_eq!(exported.len(), 1);
        let (box_stack, count) = &exported[0];
        assert_eq!(*count, 1);
        assert_eq!(package::get_address(box_stack), "depot");
        let mut contents = package::get_contents(box_stack);
        contents.sort_by_key(|stack| stack.item.id);
        assert_eq!(contents.len(), 2);
        assert_eq!((contents[0].item.id, contents[0].item_count), (iron.id, 64));
        assert_eq!((contents[1].item.id, contents[1].item_count), (gold.id, 5));
        let data = package::get_order_data(box_stack).unwrap();
        assert_eq!(
            (
                data.order_id,
                data.link_index,
                data.fragment_index,
                data.is_final,
                data.is_final_link
            ),
            (7, 0, 0, true, true)
        );
    }

    #[test]
    fn fragments_are_repacked_into_packages_of_at_most_nine_stacks() {
        let mut helper = PackageRepackageHelper::default();
        let iron = &Item::IRON_INGOT;
        let mut boxes = Vec::new();
        for fragment in 0..10 {
            boxes.push(package_of(
                &[(iron, 64)],
                &order(1, 0, fragment, fragment == 9, true),
            ));
        }
        for (index, box_stack) in boxes.iter().enumerate() {
            let completed = helper.add_package_fragment(box_stack);
            assert_eq!(completed, if index == 9 { 1 } else { -1 });
        }
        // 640 iron fill one package of nine 64-stacks and spill into a second.
        let exported = helper.repack(1);
        assert_eq!(exported.len(), 2);
        let first = package::get_contents(&exported[0].0);
        assert_eq!(first.len(), 9);
        assert_eq!(exported[0].0.get_max_stack_size(), 1);
        let second = package::get_contents(&exported[1].0);
        assert_eq!((second.len(), second[0].item_count), (1, 64));
    }

    #[test]
    fn a_missing_fragment_keeps_the_order_open() {
        let mut helper = PackageRepackageHelper::default();
        let iron = &Item::IRON_INGOT;
        let first = package_of(&[(iron, 10)], &order(3, 0, 0, false, false));
        let last = package_of(&[(iron, 10)], &order(3, 0, 2, true, true));
        assert_eq!(helper.add_package_fragment(&first), -1);
        assert_eq!(helper.add_package_fragment(&last), -1);
    }
}
