//! Create's millstone (`create:millstone`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.millstone`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, PathComputationType, PlacedArgs,
    UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs, stop_vertical_movement_after_fall,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::mods::create::kinetics::processing::roll_results;
use crate::mods::create::logistics::inventory::{self, ItemHandler, SlotBuffer, insert_stacked};
use crate::mods::create::wrench;
use crate::world::World;

pub const MILLSTONE: &str = "create:millstone";

/// `CStress.setImpact(4.0)` on `AllBlocks.MILLSTONE`.
const STRESS_IMPACT: f32 = 4.0;
/// The slots of `inputInv` and `outputInv`.
const INPUT_SLOTS: usize = 1;
const OUTPUT_SLOTS: usize = 9;
/// The timer the millstone waits once an input has no milling recipe.
const NO_RECIPE_TIMER: i32 = 100;

/// Create's `MillstoneBlockEntity`: one input, nine output slots, and a
/// timer that runs down by how fast the millstone turns.
pub struct MillstoneBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    input: SlotBuffer,
    output: SlotBuffer,
    timer: AtomicI32,
    changed: AtomicBool,
}

impl MillstoneBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            input: SlotBuffer::new(INPUT_SLOTS),
            output: SlotBuffer::new(OUTPUT_SLOTS),
            timer: AtomicI32::new(0),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let millstone = Self::new(position);
        *millstone
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        millstone
            .timer
            .store(nbt.get_int("Timer").unwrap_or(0), Ordering::Relaxed);
        let input = SlotBuffer::from_nbt(
            nbt.get_compound("InputInventory")
                .unwrap_or(&NbtCompound::new()),
            INPUT_SLOTS,
        );
        let output = SlotBuffer::from_nbt(
            nbt.get_compound("OutputInventory")
                .unwrap_or(&NbtCompound::new()),
            OUTPUT_SLOTS,
        );
        for slot in 0..INPUT_SLOTS {
            millstone.input.set_stack(slot, input.stack_in_slot(slot));
        }
        for slot in 0..OUTPUT_SLOTS {
            millstone.output.set_stack(slot, output.stack_in_slot(slot));
        }
        millstone
    }

    /// `getSpeed`, as the block entity reads it.
    fn speed(&self) -> f32 {
        kinetics::cell_speed(&self.kinetic)
    }

    /// `getProcessingSpeed`: the timer steps per tick.
    fn processing_speed(&self) -> i32 {
        ((self.speed().abs() / 16.0) as i32).clamp(1, 512)
    }

    /// The milling recipe of the input, or of `stack` when asked.
    fn recipe(item: &Item) -> Option<&'static pumpkin_data::mods::ProcessingRecipe> {
        pumpkin_data::mods::processing_recipe("create:milling", item)
    }

    /// `tick`: a full output slot stops everything; the timer counts the
    /// recipe down, and starts one for what is in the input.
    fn tick_millstone(&self, world: &Arc<World>) {
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
        let speed = self.speed();
        if speed == 0.0 {
            return;
        }
        for slot in 0..OUTPUT_SLOTS {
            let stack = self.output.stack_in_slot(slot);
            if i32::from(stack.item_count) == i32::from(self.output.slot_limit(slot)) {
                return;
            }
        }
        let timer = self.timer.load(Ordering::Relaxed);
        if timer > 0 {
            let next = timer - self.processing_speed();
            self.timer.store(next, Ordering::Relaxed);
            if next <= 0 {
                self.process();
            }
            self.changed.store(true, Ordering::Relaxed);
            return;
        }
        let input = self.input.stack_in_slot(0);
        if input.is_empty() {
            return;
        }
        let next = Self::recipe(input.item).map_or(NO_RECIPE_TIMER, |recipe| {
            i32::try_from(recipe.time).unwrap_or(i32::MAX)
        });
        self.timer.store(next, Ordering::Relaxed);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `process`: one item of the input becomes the recipe's rolls in the
    /// output, when there is a recipe for it.
    fn process(&self) {
        let input = self.input.stack_in_slot(0);
        let Some(recipe) = Self::recipe(input.item) else {
            return;
        };
        let mut left = input;
        left.decrement(1);
        self.input.set_stack(0, left);
        for stack in roll_results(recipe) {
            // What does not fit is lost, as the roll gives no place to keep it.
            let _ = insert_stacked(&self.output, &stack, false);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `MillstoneBlock.useItemOn` with an empty hand: the output goes to the
    /// player, or the input when the output is empty.
    fn take_contents(&self, player: &Arc<Player>) {
        let mut empty_output = true;
        for slot in 0..OUTPUT_SLOTS {
            let stack = self.output.stack_in_slot(slot);
            if stack.is_empty() {
                continue;
            }
            empty_output = false;
            self.output.set_stack(slot, ItemStack::EMPTY.clone());
            offer_or_drop_stack(player.as_ref(), stack);
        }
        if empty_output {
            let stack = self.input.stack_in_slot(0);
            self.input.set_stack(0, ItemStack::EMPTY.clone());
            offer_or_drop_stack(player.as_ref(), stack);
        }
        self.changed.store(true, Ordering::Relaxed);
    }
}

impl KineticEntity for MillstoneBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

/// `MillstoneInventoryHandler`: the input takes only what mills, the output
/// is only taken from.
impl ItemHandler for MillstoneBlockEntity {
    fn slots(&self) -> usize {
        INPUT_SLOTS + OUTPUT_SLOTS
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.handler(slot).map_or_else(
            || ItemStack::EMPTY.clone(),
            |(handler, slot)| handler.stack_in_slot(slot),
        )
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if !self.is_item_valid(slot, stack) {
            return stack.clone();
        }
        let remainder = self.input.insert(0, stack, simulate);
        if !simulate && remainder.item_count != stack.item_count {
            self.changed.store(true, Ordering::Relaxed);
        }
        remainder
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if slot == 0 {
            return ItemStack::EMPTY.clone();
        }
        let extracted = match self.handler(slot) {
            Some((handler, slot)) => handler.extract(slot, amount, simulate),
            None => ItemStack::EMPTY.clone(),
        };
        if !simulate && !extracted.is_empty() {
            self.changed.store(true, Ordering::Relaxed);
        }
        extracted
    }

    fn slot_limit(&self, slot: usize) -> u8 {
        self.handler(slot)
            .map_or(0, |(handler, slot)| handler.slot_limit(slot))
    }

    fn is_item_valid(&self, slot: usize, stack: &ItemStack) -> bool {
        slot == 0 && !stack.is_empty() && Self::recipe(stack.item).is_some()
    }
}

impl MillstoneBlockEntity {
    /// The slots' handler: the first slot is the input, the rest the output.
    fn handler(&self, slot: usize) -> Option<(&dyn ItemHandler, usize)> {
        match slot {
            0 => Some((&self.input, 0)),
            slot if slot < INPUT_SLOTS + OUTPUT_SLOTS => Some((&self.output, slot - 1)),
            _ => None,
        }
    }
}

impl BlockEntity for MillstoneBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            false,
        ) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        self.tick_millstone(world);
    }

    /// `write`: the timer, both inventories, and the kinetic data.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        nbt.put_int("Timer", self.timer.load(Ordering::Relaxed));
        let mut input = NbtCompound::new();
        self.input.write(&mut input);
        nbt.put_compound("InputInventory", input);
        let mut output = NbtCompound::new();
        self.output.write(&mut output);
        nbt.put_compound("OutputInventory", output);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        MILLSTONE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `destroy`: what it holds drops.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = Arc::clone(&self) as Arc<dyn BlockEntity>;
        kinetics::removed(world, &entity);
        let at = position.to_centered_f64();
        for stack in self
            .input
            .stacks()
            .into_iter()
            .chain(self.output.stacks())
            .filter(|stack| !stack.is_empty())
        {
            world.drop_stack_at(at, Vector3::default(), stack);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The millstone block entity at `position`.
#[must_use]
pub fn millstone_at(world: &World, position: &BlockPos) -> Option<Arc<MillstoneBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// Create's `MillstoneBlock`: turned from below through its cogwheel, an
/// empty-hand click takes what it holds, and items that land on it are milled.
pub struct MillstoneBlock;

impl BlockMetadata for MillstoneBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[MILLSTONE])
    }
}

impl BlockBehaviour for MillstoneBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        millstone_clicked(args.world, args.position, args.player)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if !args.item_stack.is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        millstone_clicked(args.world, args.position, args.player)
    }

    /// `updateEntityAfterFallOn`: an item entity is put into the millstone
    /// it landed on, or the one below it.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        stop_vertical_movement_after_fall(args.entity);
        let world = args.entity.get_entity().world.load_full();
        let at = args.entity.get_entity().block_pos.load();
        let entity: &dyn EntityBase = args.entity;
        let Some(item) = entity.cast_any().downcast_ref::<ItemEntity>() else {
            return;
        };
        let position = [at, at.down()]
            .into_iter()
            .find(|position| millstone_at(&world, position).is_some());
        let Some(position) = position else {
            return;
        };
        let Some(millstone) = millstone_at(&world, &position) else {
            return;
        };
        let mut stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if stack.is_empty() {
            return;
        }
        let taken = std::mem::replace(&mut *stack, ItemStack::EMPTY.clone());
        let remainder = millstone.insert(0, &taken, false);
        if remainder.is_empty() {
            drop(stack);
            args.entity.get_entity().remove();
        } else {
            *stack = remainder;
        }
    }

    fn is_pathfindable(
        &self,
        _state: &pumpkin_data::BlockState,
        _kind: PathComputationType,
    ) -> bool {
        false
    }
}

fn millstone_clicked(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
) -> BlockActionResult {
    let Some(millstone) = millstone_at(world, position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    millstone.take_contents(player);
    BlockActionResult::Success
}
