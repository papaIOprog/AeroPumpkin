//! Create's depot: a block that holds one stack for belts, funnels, arms
//! and players to take.
//!
//! `C:` is `com.simibubi.create.content.logistics.depot`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{BlockDirection, BlockId, BlockState, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::funnel;
use super::inventory::{self, ItemHandler};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnPlaceArgs,
    PathComputationType, UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs,
    stop_vertical_movement_after_fall,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::kinetics::belt::TransportedItemStack;
use crate::mods::create::kinetics::{self, Processing, TransportedResult};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::world::World;

pub const DEPOT: &str = "create:depot";

/// `AllSoundEvents.DEPOT_SLIDE`.
const DEPOT_SLIDE: &str = "create:depot_slide";
/// `AllSoundEvents.DEPOT_PLOP`.
const DEPOT_PLOP: &str = "create:depot_plop";

/// `DepotBehaviour.processingOutputBuffer`: what a press or a fan above the
/// depot leaves, slots after the held stack's.
const OUTPUT_SLOTS: usize = 8;

/// Create's `DepotBlockEntity` over `DepotBehaviour`.
///
/// It holds one stack on its way to the middle, and an output buffer a
/// press above would leave.
pub struct DepotBlockEntity {
    position: BlockPos,
    /// `heldItem`.
    held: Mutex<Option<TransportedItemStack>>,
    output: Mutex<Vec<ItemStack>>,
    /// What the clients have yet to hear, and a sound yet to play.
    changed: AtomicBool,
    sound: Mutex<Option<&'static str>>,
}

impl DepotBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            held: Mutex::new(None),
            output: Mutex::new(vec![ItemStack::EMPTY.clone(); OUTPUT_SLOTS]),
            changed: AtomicBool::new(false),
            sound: Mutex::new(None),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let depot = Self::new(position);
        *depot
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_compound("HeldItem")
            .and_then(TransportedItemStack::from_nbt);
        let empty = NbtCompound::new();
        let buffer = nbt.get_compound("OutputBuffer").unwrap_or(&empty);
        if let Some(stacks) = inventory::read_stacks(buffer) {
            let mut output = depot
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (slot, stack) in output.iter_mut().zip(stacks) {
                *slot = stack;
            }
        }
        depot
    }

    /// `getHeldItemStack`.
    fn held_stack(&self) -> ItemStack {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or_else(|| ItemStack::EMPTY.clone(), |held| held.stack.clone())
    }

    /// `isOutputEmpty`.
    fn is_output_empty(&self) -> bool {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(ItemStack::is_empty)
    }

    /// `isOccupied`: a plain depot takes nothing while it holds something.
    pub(in crate::mods::create) fn is_occupied(&self) -> bool {
        !self.held_stack().is_empty() || !self.is_output_empty()
    }

    /// Whether the depot holds nothing: `isEmpty`.
    fn is_empty(&self) -> bool {
        self.held_stack().is_empty() && self.is_output_empty()
    }

    /// `notifyUpdate`, at the next tick, with the sound of a stack put on.
    fn changed(&self, sound: Option<&'static str>) {
        self.changed.store(true, Ordering::Relaxed);
        if sound.is_some() {
            *self
                .sound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = sound;
        }
    }

    /// `DepotBehaviour.insert`: a depot holds one stack, no more than the
    /// stack's size; what did not fit.
    fn insert(&self, mut item: TransportedItemStack, simulate: bool) -> ItemStack {
        let max = item.stack.get_max_stack_size();
        let returned = if item.stack.item_count > max {
            item.stack.copy_with_count(item.stack.item_count - max)
        } else {
            ItemStack::EMPTY.clone()
        };
        if simulate {
            return returned;
        }
        let sound = if !self.is_empty() {
            None
        } else if item.inserted_from.to_axis() == Axis::Y {
            Some(DEPOT_PLOP)
        } else {
            Some(DEPOT_SLIDE)
        };
        if item.stack.item_count > max {
            item.stack.set_count(max);
        }
        *self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item);
        self.changed(sound);
        returned
    }

    /// `tryInsertingFromSide`: what a belt hands the depot from `side`.
    pub(in crate::mods::create) fn try_inserting_from_side(
        &self,
        transported: &TransportedItemStack,
        side: BlockDirection,
        simulate: bool,
    ) -> ItemStack {
        if self.is_occupied() {
            return transported.stack.clone();
        }
        let mut item = transported.clone();
        item.belt_position = if side.to_axis() == Axis::Y { 0.5 } else { 0.0 };
        item.inserted_from = side;
        item.prev_side_offset = item.side_offset;
        item.prev_belt_position = item.belt_position;
        self.insert(item, simulate)
    }

    /// `DepotBehaviour.handleBeltFunnelOutput`: exports the output buffer or
    /// the held stack into a pulling belt funnel standing on top of the depot.
    fn handle_belt_funnel_output(&self, world: &Arc<World>) -> bool {
        let funnel_state = world.get_block_state_id(&self.position.up());
        if funnel::funnel_facing(funnel_state).is_none() {
            return false;
        }

        for slot in 0..OUTPUT_SLOTS {
            let previous = self
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(slot)
                .cloned()
                .unwrap_or_else(|| ItemStack::EMPTY.clone());
            if previous.is_empty() {
                continue;
            }
            let Some(after) =
                funnel::try_exporting_to_belt_funnel(world, &self.position, &previous, None, false)
            else {
                return false;
            };
            if after.item_count != previous.item_count {
                if let Some(entry) = self
                    .output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_mut(slot)
                {
                    *entry = after;
                }
                self.changed(None);
                self.flush(world);
                return true;
            }
        }

        let previous = self.held_stack();
        if previous.is_empty() {
            return false;
        }
        let Some(after) =
            funnel::try_exporting_to_belt_funnel(world, &self.position, &previous, None, false)
        else {
            return false;
        };
        if after.item_count != previous.item_count {
            let mut held = self
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if after.is_empty() {
                *held = None;
            } else if let Some(item) = held.as_mut() {
                item.stack = after;
            }
            drop(held);
            self.changed(None);
            self.flush(world);
            return true;
        }
        false
    }

    /// `DepotBehaviour.tick` processing step: calls a processor two blocks
    /// above the depot and writes its [`TransportedResult`] back to the held
    /// stack and output buffer.
    fn handle_belt_processing(&self, world: &Arc<World>) {
        let Some(entity) = kinetics::processor_above(world, &self.position) else {
            return;
        };
        let Some(processor) = entity.belt_processor() else {
            return;
        };
        let Some(mut item) = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        if !item.locked && kinetics::is_processing_blocked(world, &self.position) {
            return;
        }

        let before = item.stack.clone();
        let was_locked = item.locked;
        let (outcome, result) = if was_locked {
            processor.held(world, &mut item, &self.position)
        } else {
            processor.received(world, &mut item, &self.position)
        };

        let mut drops = Vec::new();
        let mut dirty = false;
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if result.unchanged(&before) {
            if held.is_some() {
                *held = Some(item);
            }
        } else {
            self.apply_result(&mut held, result, &mut drops);
            dirty = true;
        }
        if held.is_none() || outcome == Processing::Remove {
            *held = None;
            dirty = true;
        } else if let Some(current) = held.as_mut() {
            current.locked = outcome == Processing::Hold;
            if current.locked != was_locked || !ItemStack::are_equal(&before, &current.stack) {
                dirty = true;
            }
        }
        drop(held);
        let at = self.position.to_centered_f64() + Vector3::new(0.0, 0.5, 0.0);
        for stack in drops {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
        if dirty {
            self.changed(None);
            self.flush(world);
        }
    }

    /// `DepotBehaviour.applyToAllItems`: lets a fan or other processor work
    /// on the held stack when it sits within `max_distance` of the centre.
    pub(in crate::mods::create) fn process_held<F>(
        &self,
        world: &Arc<World>,
        max_distance: f32,
        process: F,
    ) where
        F: FnOnce(&mut TransportedItemStack) -> TransportedResult,
    {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(item) = held.as_mut() else {
            return;
        };
        if 0.5 - item.belt_position > max_distance {
            return;
        }
        let before = item.stack.clone();
        let result = process(item);
        if result.unchanged(&before) {
            return;
        }
        let mut drops = Vec::new();
        self.apply_result(&mut held, result, &mut drops);
        drop(held);
        let at = self.position.to_centered_f64() + Vector3::new(0.0, 0.5, 0.0);
        for stack in drops {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
        self.changed(None);
        self.flush(world);
    }

    /// Writes a changed [`TransportedResult`] into `held` and the output buffer.
    fn apply_result(
        &self,
        held: &mut Option<TransportedItemStack>,
        result: TransportedResult,
        drops: &mut Vec<ItemStack>,
    ) {
        match result {
            TransportedResult::DoNothing => {}
            TransportedResult::Remove => *held = None,
            TransportedResult::Convert {
                outputs,
                held: next,
            } => {
                *held = next.map(|mut item| {
                    item.belt_position = 0.5;
                    item.prev_belt_position = 0.5;
                    item
                });
                let mut buffer = self
                    .output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for mut out in outputs {
                    if held.as_ref().is_none_or(|h| h.stack.is_empty()) {
                        out.belt_position = 0.5;
                        out.prev_belt_position = 0.5;
                        *held = Some(out);
                        continue;
                    }
                    let remainder = inventory::insert_into_slice(&mut buffer, &out.stack, false);
                    if !remainder.is_empty() {
                        drops.push(remainder);
                    }
                }
            }
        }
    }
}

/// `DepotItemHandler`: the held stack is slot 0, the output buffer the rest.
impl ItemHandler for DepotBlockEntity {
    fn slots(&self) -> usize {
        1 + OUTPUT_SLOTS
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        if slot == 0 {
            return self.held_stack();
        }
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot - 1)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if slot != 0 || self.is_occupied() {
            return stack.clone();
        }
        self.insert(TransportedItemStack::new(stack.clone()), simulate)
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if slot != 0 {
            let mut output = self
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(stack) = output.get_mut(slot - 1) else {
                return ItemStack::EMPTY.clone();
            };
            if stack.is_empty() {
                return ItemStack::EMPTY.clone();
            }
            let extracted = stack.copy_with_count(amount.min(stack.item_count));
            if !simulate {
                stack.decrement(extracted.item_count);
                self.changed(None);
            }
            return extracted;
        }
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(item) = held.as_mut() else {
            return ItemStack::EMPTY.clone();
        };
        let extracted = item
            .stack
            .copy_with_count(amount.min(item.stack.item_count));
        if !simulate {
            item.stack.decrement(extracted.item_count);
            if item.stack.is_empty() {
                *held = None;
            }
            self.changed(None);
        }
        extracted
    }

    fn slot_limit(&self, slot: usize) -> u8 {
        if slot == 0 {
            let held = self.held_stack();
            if held.is_empty() {
                64
            } else {
                held.get_max_stack_size()
            }
        } else {
            64
        }
    }

    fn is_item_valid(&self, slot: usize, _stack: &ItemStack) -> bool {
        slot == 0
    }
}

/// The depot at `position`.
#[must_use]
pub fn depot_at(world: &World, position: &BlockPos) -> Option<Arc<DepotBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// The depot among block entities, if `entity` is one.
#[must_use]
pub fn as_depot(entity: &Arc<dyn BlockEntity>) -> Option<Arc<DepotBlockEntity>> {
    inventory::downcast_block_entity(entity)
}

impl BlockEntity for DepotBlockEntity {
    /// `DepotBehaviour.tick`: the held stack slides to the middle. What
    /// changed since the last tick is told and heard here too.
    fn tick(&self, world: &Arc<World>) {
        self.flush(world);
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(item) = held.as_mut() else {
            return;
        };
        item.prev_belt_position = item.belt_position;
        item.prev_side_offset = item.side_offset;
        let diff = 0.5 - item.belt_position;
        if diff > 1.0 / 512.0 {
            if diff > 1.0 / 32.0 && !mods::item_has_tag(item.stack.item, "create:upright_on_belt") {
                item.angle += 1;
            }
            item.belt_position += diff / 4.0;
        }
        let centered = diff < 1.0 / 16.0;
        drop(held);
        if centered {
            if self.handle_belt_funnel_output(world) {
                return;
            }
            self.handle_belt_processing(world);
        }
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(item) = held.as_ref() {
            nbt.put_compound("HeldItem", item.nbt());
        }
        let mut buffer = NbtCompound::new();
        inventory::write_stacks(
            &self
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            &mut buffer,
        );
        nbt.put_compound("OutputBuffer", buffer);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        DEPOT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `DepotBehaviour.destroy`: what it holds drops.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let at = self.position.to_centered_f64();
        let held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let output = std::mem::take(
            &mut *self
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for stack in held
            .map(|item| item.stack)
            .into_iter()
            .chain(output)
            .filter(|stack| !stack.is_empty())
        {
            world.drop_stack_at(at, Vector3::default(), stack);
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl DepotBlockEntity {
    /// `sendData`, and the sound of a stack that came.
    fn flush(&self, world: &Arc<World>) {
        if let Some(sound) = self
            .sound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            play_named_sound(
                world,
                sound,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.2,
                1.0,
                None,
            );
        }
        if self.changed.swap(false, Ordering::Relaxed)
            && let Some(entity) = world.get_block_entity(&self.position)
        {
            world.update_block_entity(&entity);
        }
    }
}

/// `SharedDepotBlockMethods.onUse`: a click from above gives the held
/// stack and the outputs to the player, and a stack in the hand goes on
/// the depot instead.
fn on_use(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    hand: Option<&mut ItemStack>,
) -> BlockActionResult {
    let Some(depot) = depot_at(world, position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let was_empty_handed = hand.as_ref().is_none_or(|stack| stack.is_empty());
    let keeps_hand = hand
        .as_ref()
        .is_some_and(|stack| is_item(stack, "create:mechanical_arm"));
    let taken = depot
        .held
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .map(|item| item.stack);
    let output = std::mem::take(
        &mut *depot
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    if let Some(stack) = taken {
        offer_or_drop_stack(player.as_ref(), stack);
        world.play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Players,
            &position.to_centered_f64(),
            0.2,
            1.0,
        );
    }
    for stack in output {
        offer_or_drop_stack(player.as_ref(), stack);
    }
    if !was_empty_handed
        && !keeps_hand
        && let Some(stack) = hand
        && !stack.is_empty()
    {
        let mut item = TransportedItemStack::new(stack.clone());
        item.inserted_from = player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        item.prev_belt_position = 0.25;
        item.belt_position = 0.25;
        *depot
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item);
        *stack = ItemStack::EMPTY.clone();
        play_named_sound(
            world,
            DEPOT_SLIDE,
            SoundCategory::Blocks,
            &position.to_centered_f64(),
            0.2,
            1.0,
            None,
        );
    }
    depot.changed(None);
    BlockActionResult::Success
}

/// `SharedDepotBlockMethods.onLanded`: an item entity that falls onto the
/// depot is put on it.
fn on_landed(world: &Arc<World>, position: &BlockPos, entity: &dyn EntityBase) {
    let Some(item) = entity.cast_any().downcast_ref::<ItemEntity>() else {
        return;
    };
    let mut stack = item
        .get_item_stack()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if stack.is_empty() {
        return;
    }
    let Some(depot) = depot_at(world, position) else {
        return;
    };
    let taken = std::mem::replace(&mut *stack, ItemStack::EMPTY.clone());
    let remainder = depot.try_inserting_from_side(
        &TransportedItemStack::new(taken),
        BlockDirection::Down,
        false,
    );
    if remainder.is_empty() {
        drop(stack);
        entity.get_entity().remove();
    } else {
        *stack = remainder;
    }
}

/// `SharedDepotBlockMethods.getComparatorInputOverride`: how full the depot
/// is, by what one stack of the held kind holds.
fn comparator_input(world: &World, position: &BlockPos) -> u8 {
    let Some(depot) = depot_at(world, position) else {
        return 0;
    };
    let held = depot.held_stack();
    let present: u32 = depot
        .output
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .chain(std::iter::once(&held))
        .map(|stack| u32::from(stack.item_count))
        .sum();
    let max = if held.is_empty() {
        64
    } else {
        u32::from(held.get_max_stack_size())
    };
    let fill = f64::from(present) / f64::from(max);
    (fill * 14.0).floor().clamp(0.0, 14.0) as u8 + u8::from(fill > 0.0)
}

/// Create's `DepotBlock`.
pub struct DepotBlock;

impl BlockMetadata for DepotBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[DEPOT])
    }
}

impl BlockBehaviour for DepotBlock {
    /// `ProperWaterloggedBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        set_props(
            args.block,
            args.block.default_state.id,
            &[("waterlogged", bool_str(args.replacing.water_source()))],
        )
    }

    /// `useWithoutItem`.
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if *args.hit.face != BlockDirection::Up {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        on_use(args.world, args.position, args.player, None)
    }

    /// `useItemOn`.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if *args.hit.face != BlockDirection::Up {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        on_use(
            args.world,
            args.position,
            args.player,
            Some(args.item_stack),
        )
    }

    /// `updateEntityAfterFallOn`: an item entity that lands is put on the
    /// depot under it.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        stop_vertical_movement_after_fall(args.entity);
        let world = args.entity.get_entity().world.load_full();
        let position = args.entity.get_entity().block_pos.load();
        on_landed(&world, &position, args.entity);
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(comparator_input(args.world, args.position))
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}
