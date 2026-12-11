//! Create's creative crate (`create:creative_crate`) and item hatch
//! (`create:item_hatch`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.crate` and
//! `com.simibubi.create.content.logistics.itemHatch`.

use std::any::Any;
use std::sync::Arc;

use pumpkin_data::block_properties::Axis;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, mods};
use pumpkin_inventory::inventory::Inventory;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::filter::{self, FilteringBehaviour};
use super::inventory::{self, ItemHandler};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, NormalUseArgs, OnPlaceArgs, OnScheduledTickArgs,
    OnShortInteractArgs, PathComputationType, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

pub const CREATIVE_CRATE: &str = "create:creative_crate";
pub const ITEM_HATCH: &str = "create:item_hatch";

const ITEM_HATCH_SOUND: &str = "create:item_hatch";
/// `ItemHatchBlock.useItemOn` schedules close 10 ticks later.
const HATCH_OPEN_TICKS: u8 = 10;
/// `HatchFilterSlot`: `scale = 0.5 * 0.965`, hit radius = `scale / 2`.
const HATCH_SLOT_RADIUS_SQ: f64 = (0.25 * 0.965) * (0.25 * 0.965);

// ---------------------------------------------------------------------------
// Creative Crate (`CreativeCrateBlockEntity`, `BottomlessItemHandler`).
// ---------------------------------------------------------------------------

/// Create's `CreativeCrateBlockEntity`: infinite supply of its filter item
/// from slot 0, and voids anything inserted.
pub struct CreativeCrateBlockEntity {
    position: BlockPos,
    filtering: FilteringBehaviour,
}

impl CreativeCrateBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let crate_be = Self::new(position);
        crate_be.filtering.read_nbt(nbt);
        crate_be
    }
}

/// `BottomlessItemHandler`: 2 slots; slot 0 supplies a full stack of the
/// filter item, slot 1 is always empty, and inserts always discard cleanly.
impl ItemHandler for CreativeCrateBlockEntity {
    fn slots(&self) -> usize {
        2
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        if slot == 1 {
            return ItemStack::EMPTY.clone();
        }
        let filter = self.filtering.filter();
        if filter.is_empty() {
            ItemStack::EMPTY.clone()
        } else {
            filter.copy_with_count(filter.get_max_stack_size())
        }
    }

    fn insert(&self, _slot: usize, _stack: &ItemStack, _simulate: bool) -> ItemStack {
        ItemStack::EMPTY.clone()
    }

    fn extract(&self, slot: usize, amount: u8, _simulate: bool) -> ItemStack {
        if slot == 1 {
            return ItemStack::EMPTY.clone();
        }
        let filter = self.filtering.filter();
        if filter.is_empty() {
            ItemStack::EMPTY.clone()
        } else {
            filter.copy_with_count(amount.min(filter.get_max_stack_size()))
        }
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl BlockEntity for CreativeCrateBlockEntity {
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.filtering.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        CREATIVE_CRATE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        self.filtering.destroy(world, position);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The creative crate block entity at `position`.
#[must_use]
pub fn creative_crate_at(
    world: &World,
    position: &BlockPos,
) -> Option<Arc<CreativeCrateBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

fn crate_slot_hit(cursor_pos: &Vector3<f32>) -> bool {
    filter::hit_within(cursor_pos, Vector3::new(0.5, 13.5 / 16.0, 0.5))
}

fn try_crate_filter_click(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    cursor_pos: &Vector3<f32>,
    hand: Hand,
    held: &ItemStack,
) -> Option<BlockActionResult> {
    if player.get_entity().is_sneaking()
        || !player.may_build()
        || !filter::can_short_interact(held)
        || !crate_slot_hit(cursor_pos)
    {
        return None;
    }
    let crate_be = creative_crate_at(world, position)?;
    if crate_be
        .filtering
        .on_short_interact(world, position, player, hand)
        && let Some(entity) = world.get_block_entity(position)
    {
        world.update_block_entity(&entity);
    }
    Some(BlockActionResult::Success)
}

/// Create's `CreativeCrateBlock`.
pub struct CreativeCrateBlock;

impl BlockMetadata for CreativeCrateBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CREATIVE_CRATE])
    }
}

impl BlockBehaviour for CreativeCrateBlock {
    /// `WrenchableDirectionalBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args.player.get_entity().get_entity_facing_order()[0].to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing))],
        )
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(result) = try_crate_filter_click(
            args.world,
            args.position,
            args.player,
            args.hit.cursor_pos,
            Hand::Right,
            ItemStack::EMPTY,
        ) {
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let hand = hand_from_slot(args.equipment_slot);
        if let Some(result) = try_crate_filter_click(
            args.world,
            args.position,
            args.player,
            args.hit.cursor_pos,
            hand,
            args.item_stack,
        ) {
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(crate_be) = creative_crate_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if crate_be
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            if let Some(entity) = args.world.get_block_entity(args.position) {
                args.world.update_block_entity(&entity);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Item Hatch (`ItemHatchBlock`, `ItemHatchBlockEntity`, `HatchFilterSlot`).
// ---------------------------------------------------------------------------

/// Create's `ItemHatchBlockEntity`: holds the hatch's filter slot.
pub struct ItemHatchBlockEntity {
    position: BlockPos,
    filtering: FilteringBehaviour,
}

impl ItemHatchBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let hatch = Self::new(position);
        hatch.filtering.read_nbt(nbt);
        hatch
    }
}

impl BlockEntity for ItemHatchBlockEntity {
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.filtering.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ITEM_HATCH
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        self.filtering.destroy(world, position);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The item hatch block entity at `position`.
#[must_use]
pub fn item_hatch_at(world: &World, position: &BlockPos) -> Option<Arc<ItemHatchBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `HatchFilterSlot.testHit`: voxel `(8, 5.15, 9.5)` rotated by `facing`, then
/// shifted by `-0.125` in Y, within radius `0.5 * 0.965 / 2`.
fn hatch_slot_hit(state: BlockStateId, cursor_pos: &Vector3<f32>) -> bool {
    let facing = mods::state_prop(state, "facing")
        .and_then(crate::mods::create::contraption::direction)
        .unwrap_or(BlockDirection::North);
    let Some(mut offset) = filter::offset_for_horizontal(facing, 8.0, 5.15, 9.5) else {
        return false;
    };
    offset.y -= 0.125;
    let dx = f64::from(cursor_pos.x) - offset.x;
    let dy = f64::from(cursor_pos.y) - offset.y;
    let dz = f64::from(cursor_pos.z) - offset.z;
    dx * dx + dy * dy + dz * dz < HATCH_SLOT_RADIUS_SQ
}

const fn hand_from_slot(slot: &EquipmentSlot) -> Hand {
    if matches!(slot, EquipmentSlot::OffHand(_)) {
        Hand::Left
    } else {
        Hand::Right
    }
}

/// `ItemHatchBlock.useItemOn`: deposits either the held hotbar slot (standing)
/// or the main backpack slots 9..36 (sneaking) into the inventory attached
/// behind the hatch.
fn deposit_via_hatch(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    state: BlockStateId,
    block: &pumpkin_data::Block,
) -> BlockActionResult {
    let Some(facing) =
        mods::state_prop(state, "facing").and_then(crate::mods::create::contraption::direction)
    else {
        return BlockActionResult::Fail;
    };
    let target_pos = position.offset(facing.to_offset());
    let Some(target) = inventory::handler_at(world, &target_pos) else {
        return BlockActionResult::Fail;
    };
    let Some(hatch) = item_hatch_at(world, position) else {
        return BlockActionResult::Fail;
    };

    let deposit_in_hand = !player.get_entity().is_sneaking();
    let inventory = player.inventory();
    let selected = inventory.get_selected_slot() as usize;
    let mut failed = Vec::new();
    let mut any_inserted = false;

    for slot in 0..PlayerInventory::MAIN_SIZE {
        let is_hotbar = slot < 9;
        if is_hotbar != deposit_in_hand {
            continue;
        }
        if deposit_in_hand && slot != selected {
            continue;
        }
        let stack = inventory.get_stack(slot);
        if stack.is_empty() {
            continue;
        }
        if !hatch.filtering.test(&stack) {
            continue;
        }
        let simulated = inventory::insert_stacked(target.as_ref(), &stack, true);
        if simulated.item_count == stack.item_count {
            continue;
        }
        let count = stack.item_count - simulated.item_count;
        let removed = inventory.remove_stack_specific(slot, count);
        let remainder = inventory::insert_stacked(target.as_ref(), &removed, false);
        any_inserted = true;
        if !remainder.is_empty() {
            failed.push(remainder);
        }
        player.sync_hand_slot(slot, inventory.get_stack(slot));
    }

    for leftover in failed {
        offer_or_drop_stack(player.as_ref(), leftover);
    }

    if !any_inserted {
        return BlockActionResult::Success;
    }

    play_named_sound(
        world,
        ITEM_HATCH_SOUND,
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        1.0,
        1.0,
        None,
    );
    world.set_block_state(
        position,
        set_props(block, state, &[("open", "true")]),
        BlockFlags::NOTIFY_ALL,
    );
    world.schedule_block_tick(block, *position, HATCH_OPEN_TICKS, TickPriority::Normal);
    let key = if deposit_in_hand {
        "create.item_hatch.deposit_item"
    } else {
        "create.item_hatch.deposit_inventory"
    };
    player.send_system_message_raw(&TextComponent::translate(key, []), true);
    BlockActionResult::Success
}

/// Create's `ItemHatchBlock`.
pub struct ItemHatchBlock;

impl BlockMetadata for ItemHatchBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ITEM_HATCH])
    }
}

impl BlockBehaviour for ItemHatchBlock {
    /// `ItemHatchBlock.getStateForPlacement`: faces into the clicked wall.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = if args.direction.to_axis() == Axis::Y {
            BlockDirection::North
        } else {
            // `args.direction` is `clicked_face.opposite()`, which points into the wall.
            args.direction
        };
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

    /// Disallows placing a hatch on vertical faces (`getStateForPlacement`
    /// returns `null` when `clickedFace.getAxis().isVertical()`).
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.direction.is_none_or(|dir| dir.to_axis() != Axis::Y)
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if !args.player.get_entity().is_sneaking()
            && args.player.may_build()
            && hatch_slot_hit(state, args.hit.cursor_pos)
            && let Some(hatch) = item_hatch_at(args.world, args.position)
        {
            if hatch.filtering.on_short_interact(
                args.world,
                args.position,
                args.player,
                Hand::Right,
            ) && let Some(entity) = args.world.get_block_entity(args.position)
            {
                args.world.update_block_entity(&entity);
            }
            return BlockActionResult::Success;
        }
        deposit_via_hatch(args.world, args.position, args.player, state, args.block)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let state = args.world.get_block_state_id(args.position);
        let hand = hand_from_slot(args.equipment_slot);
        if !args.player.get_entity().is_sneaking()
            && args.player.may_build()
            && filter::can_short_interact(args.item_stack)
            && hatch_slot_hit(state, args.hit.cursor_pos)
            && let Some(hatch) = item_hatch_at(args.world, args.position)
        {
            if hatch
                .filtering
                .on_short_interact(args.world, args.position, args.player, hand)
                && let Some(entity) = args.world.get_block_entity(args.position)
            {
                args.world.update_block_entity(&entity);
            }
            return BlockActionResult::Success;
        }
        deposit_via_hatch(args.world, args.position, args.player, state, args.block)
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(hatch) = item_hatch_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if hatch
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            if let Some(entity) = args.world.get_block_entity(args.position) {
                args.world.update_block_entity(&entity);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if mods::state_prop(state, "open") == Some("true") {
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("open", "false")]),
                BlockFlags::NOTIFY_ALL,
            );
        }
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
    fn creative_crate_supplies_infinite_filter_items_and_voids_inserts() {
        let crate_be = CreativeCrateBlockEntity::new(BlockPos::new(0, 64, 0));
        assert!(crate_be.extract(0, 64, false).is_empty());

        crate_be
            .filtering
            .set_filter(ItemStack::new(1, &Item::DIAMOND));
        assert_eq!(crate_be.stack_in_slot(0).item_count, 64);
        assert!(crate_be.stack_in_slot(1).is_empty());

        let first = crate_be.extract(0, 16, false);
        let second = crate_be.extract(0, 64, false);
        assert_eq!((first.item.id, first.item_count), (Item::DIAMOND.id, 16));
        assert_eq!((second.item.id, second.item_count), (Item::DIAMOND.id, 64));

        // Anything inserted into either slot is consumed cleanly.
        assert!(
            crate_be
                .insert(0, &ItemStack::new(32, &Item::COBBLESTONE), false)
                .is_empty()
        );
        assert!(
            crate_be
                .insert(1, &ItemStack::new(32, &Item::COBBLESTONE), false)
                .is_empty()
        );
    }
}
