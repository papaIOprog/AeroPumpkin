//! Create's packager (`create:packager`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.packager`.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::frogport;
use super::inventory::{self, Handler, ItemHandler};
use super::package;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::entities::sign::SignBlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, PathComputationType, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

pub const PACKAGER: &str = "create:packager";

/// `PackagerBlockEntity.CYCLE`: 20 ticks for pack/unpack tray animation.
const CYCLE: i32 = 20;
/// `PackagerBlockEntity.activate` button debounce cooldown (40 ticks).
const BUTTON_COOLDOWN: i32 = 40;
/// `SmartBlockEntity.lazyTickRate` default (10 ticks).
const LAZY_TICK_RATE: i32 = 10;
const DEPOT_PLOP_SOUND: &str = "create:depot_plop";

struct PackagerState {
    redstone_powered: bool,
    button_cooldown: i32,
    sign_based_address: String,
    held_box: ItemStack,
    previously_unwrapped: ItemStack,
    queued_exiting: VecDeque<ItemStack>,
    animation_ticks: i32,
    animation_inward: bool,
}

impl Default for PackagerState {
    fn default() -> Self {
        Self {
            redstone_powered: false,
            button_cooldown: 0,
            sign_based_address: String::new(),
            held_box: ItemStack::EMPTY.clone(),
            previously_unwrapped: ItemStack::EMPTY.clone(),
            queued_exiting: VecDeque::new(),
            animation_ticks: 0,
            animation_inward: true,
        }
    }
}

/// Create's `PackagerBlockEntity`.
pub struct PackagerBlockEntity {
    position: BlockPos,
    state: Mutex<PackagerState>,
    lazy_counter: AtomicI32,
    changed: AtomicBool,
    comparator_dirty: AtomicBool,
}

impl PackagerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(PackagerState::default()),
            lazy_counter: AtomicI32::new(0),
            changed: AtomicBool::new(false),
            comparator_dirty: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut state = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.redstone_powered = nbt.get_bool("Active").unwrap_or(false);
        state.animation_inward = nbt.get_bool("AnimationInward").unwrap_or(true);
        state.animation_ticks = nbt.get_int("AnimationTicks").unwrap_or(0);
        nbt.get_string("SignAddress")
            .unwrap_or("")
            .clone_into(&mut state.sign_based_address);
        state.held_box = nbt
            .get_compound("HeldBox")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        state.previously_unwrapped = nbt
            .get_compound("InsertedBox")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        drop(state);
        be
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

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        self.comparator_dirty.store(true, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `PackagerBlockEntity.updateSignAddress`: reads text from any sign
    /// attached to or adjacent to the packager.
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

    /// `PackagerBlockEntity.activate`: triggered on redstone rising edge.
    pub fn activate(&self, world: &Arc<World>) {
        let linked =
            mods::state_prop(world.get_block_state_id(&self.position), "linked") == Some("true");
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .redstone_powered = true;
        if linked {
            return;
        }
        self.update_sign_address(world);
        self.attempt_to_send(world);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.button_cooldown <= 0 {
            state.button_cooldown = BUTTON_COOLDOWN;
        }
    }

    /// `PackagerBlockEntity.attemptToSend`: packs up to 9 stacks from the
    /// attached inventory into a package item.
    fn attempt_to_send(&self, world: &Arc<World>) {
        let (busy, sign_address) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                !state.held_box.is_empty()
                    || state.animation_ticks != 0
                    || state.button_cooldown > 0,
                state.sign_based_address.clone(),
            )
        };
        if busy {
            return;
        }
        let target_pos = self.target_inventory_pos(world);
        if packager_at(world, &target_pos).is_some() {
            return;
        }
        let Some(target_inv) = inventory::handler_at(world, &target_pos) else {
            return;
        };

        let mut extracted_items: Vec<ItemStack> = Vec::new();
        let mut extracted_package: Option<ItemStack> = None;

        'outer: for _ in 0..package::PACKAGE_SLOTS {
            let mut took_any = false;
            for slot in 0..target_inv.slots() {
                let preview = target_inv.extract(slot, 64, true);
                if preview.is_empty() {
                    continue;
                }
                let bulky = package::is_package(&preview);
                if bulky && !extracted_items.is_empty() {
                    continue;
                }
                let inserted_count = merge_into_package_list(&mut extracted_items, &preview);
                if inserted_count == 0 {
                    continue;
                }
                let taken = target_inv.extract(slot, inserted_count, false);
                took_any = !taken.is_empty();
                if bulky && !taken.is_empty() {
                    extracted_package = Some(taken);
                    break 'outer;
                }
                if extracted_items.len() >= package::PACKAGE_SLOTS
                    && extracted_items
                        .iter()
                        .all(|s| s.item_count >= s.get_max_stack_size())
                {
                    break 'outer;
                }
                if took_any {
                    break;
                }
            }
            if !took_any {
                break;
            }
        }

        if extracted_items.is_empty() && extracted_package.is_none() {
            return;
        }

        let mut created_box =
            extracted_package.unwrap_or_else(|| package::containing(&extracted_items));
        package::clear_address(&mut created_box);
        if !sign_address.trim().is_empty() {
            package::set_address(&mut created_box, &sign_address);
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.held_box.is_empty() || state.animation_ticks != 0 {
            state.queued_exiting.push_back(created_box);
            return;
        }
        state.held_box = created_box;
        state.animation_inward = false;
        state.animation_ticks = CYCLE;
        drop(state);
        self.sync(world);
    }

    /// `PackagerBlockEntity.unwrapBox`: unpacks `box_stack` into the inventory
    /// attached behind this packager.
    pub fn unwrap_box(&self, world: &Arc<World>, box_stack: &ItemStack, simulate: bool) -> bool {
        if self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .animation_ticks
            > 0
        {
            return false;
        }
        let items = package::get_contents(box_stack);
        if items.is_empty() {
            if !simulate {
                self.begin_unwrap_animation(world, box_stack.clone());
            }
            return true;
        }
        let target_pos = self.target_inventory_pos(world);
        if packager_at(world, &target_pos).is_some() {
            return false;
        }
        let Some(target) = inventory::handler_at(world, &target_pos) else {
            return false;
        };
        if !can_fit_all(target.as_ref(), &items) {
            return false;
        }
        if simulate {
            return true;
        }
        for stack in &items {
            let _ = inventory::insert_stacked(target.as_ref(), stack, false);
        }
        self.begin_unwrap_animation(world, box_stack.clone());
        true
    }

    fn begin_unwrap_animation(&self, world: &Arc<World>, box_stack: ItemStack) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.previously_unwrapped = box_stack;
        state.animation_inward = true;
        state.animation_ticks = CYCLE;
        drop(state);
        self.sync(world);
    }

    /// Creates a `PackagerHandler` (`PackagerItemHandler`) bound to `world`.
    pub(crate) fn item_handler(self: &Arc<Self>, world: &Arc<World>) -> Handler {
        Arc::new(PackagerHandler {
            world: Arc::clone(world),
            packager: Arc::clone(self),
        })
    }
}

/// Simulates inserting all `items` sequentially into a snapshot of `target`
/// so multi-stack packages never falsely think two distinct items share one
/// empty slot.
fn can_fit_all(target: &dyn ItemHandler, items: &[ItemStack]) -> bool {
    let mut slots: Vec<ItemStack> = (0..target.slots())
        .map(|slot| target.stack_in_slot(slot))
        .collect();
    for stack in items {
        if stack.is_empty() {
            continue;
        }
        let mut remaining = stack.item_count;
        let max = stack.get_max_stack_size();
        // First pass: existing matching stacks.
        for (idx, in_slot) in slots.iter_mut().enumerate() {
            if remaining == 0 {
                break;
            }
            if in_slot.is_empty() || !in_slot.are_items_and_components_equal(stack) {
                continue;
            }
            let limit = max.min(target.slot_limit(idx));
            let space = limit.saturating_sub(in_slot.item_count);
            let add = space.min(remaining);
            in_slot.increment(add);
            remaining -= add;
        }
        // Second pass: empty slots.
        for (idx, in_slot) in slots.iter_mut().enumerate() {
            if remaining == 0 {
                break;
            }
            if !in_slot.is_empty() || !target.is_item_valid(idx, stack) {
                continue;
            }
            let limit = max.min(target.slot_limit(idx));
            let add = limit.min(remaining);
            if add == 0 {
                continue;
            }
            *in_slot = stack.copy_with_count(add);
            remaining -= add;
        }
        if remaining > 0 {
            return false;
        }
    }
    true
}

/// Inserts `preview` into up to `PACKAGE_SLOTS` stacked entries and returns
/// how many items fit.
fn merge_into_package_list(list: &mut Vec<ItemStack>, preview: &ItemStack) -> u8 {
    let mut remaining = preview.item_count;
    let max = preview.get_max_stack_size();
    for existing in list.iter_mut() {
        if remaining == 0 {
            break;
        }
        if existing.are_items_and_components_equal(preview) {
            let space = max.saturating_sub(existing.item_count);
            let add = space.min(remaining);
            existing.increment(add);
            remaining -= add;
        }
    }
    if remaining > 0 && list.len() < package::PACKAGE_SLOTS {
        let add = max.min(remaining);
        list.push(preview.copy_with_count(add));
        remaining -= add;
    }
    preview.item_count - remaining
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
            let _ = self.packager.unwrap_box(&self.world, stack, false);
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
            let powered = mods::state_prop(world.get_block_state_id(&self.position), "powered")
                == Some("true");
            let linked = mods::state_prop(world.get_block_state_id(&self.position), "linked")
                == Some("true");
            let should_try = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.redstone_powered {
                    state.redstone_powered = powered;
                    !linked && powered
                } else {
                    false
                }
            };
            if should_try {
                self.update_sign_address(world);
                self.attempt_to_send(world);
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
                    && let Some(next_box) = state.queued_exiting.pop_front()
                {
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
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Active", state.redstone_powered);
        nbt.put_bool("AnimationInward", state.animation_inward);
        nbt.put_int("AnimationTicks", state.animation_ticks);
        nbt.put_string("SignAddress", state.sign_based_address.clone());
        nbt.put_string("ComputerAddress", String::new());
        nbt.put_bool("HasComputerAddress", false);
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
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        PACKAGER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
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
        for stack in queued {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The packager block entity at `position`.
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
            return BlockActionResult::Pass;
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

/// Create's `PackagerBlock`.
pub struct PackagerBlock;

impl BlockMetadata for PackagerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PACKAGER])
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
            if args.world.get_block_entity(&adj).is_some() {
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
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("powered", bool_str(powered)),
                ("linked", "false"),
            ],
        )
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let previously_powered = mods::state_prop(state, "powered") == Some("true");
        let now_powered = block_receives_redstone_power(args.world, args.position);
        if previously_powered == now_powered {
            return;
        }
        args.world.set_block_state(
            args.position,
            set_props(args.block, state, &[("powered", bool_str(now_powered))]),
            BlockFlags::NOTIFY_LISTENERS,
        );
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
        if is_item(args.item_stack, frogport::PACKAGE_FROGPORT)
            || is_item(args.item_stack, "create:factory_gauge")
            || is_item(args.item_stack, "create:stock_link")
        {
            return BlockActionResult::Pass;
        }
        let Some(be) = packager_at(args.world, args.position) else {
            return BlockActionResult::Success;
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
