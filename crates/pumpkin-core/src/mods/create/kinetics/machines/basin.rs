//! Create's basin (`create:basin`) and `BasinRecipe`, which the press and
//! the mixer above a basin run on what it holds, ported from Create 6.0.10
//! (MIT).
//!
//! `C:` is `com.simibubi.create.content.processing.basin`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::{HeatLevel, ProcessingRecipe};
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockState, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::recipe::{DynamicRecipe, OwnedCraftingRecipe, OwnedRecipeIngredient};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::super::belt;
use super::burner;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetComparatorOutputArgs, NormalUseArgs,
    OnShortInteractArgs, PathComputationType, PlacedArgs, SetValueSettingsArgs,
    UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs, stop_vertical_movement_after_fall,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::mods::create::decoration::set_props;
use crate::mods::create::fluids::{
    FluidHandler, FluidStack, FluidTank, fill_item_with_fluid, fluid_from_item, read_tank_list,
    write_tank_list,
};
use crate::mods::create::kinetics::machines::BasinMachine;
use crate::mods::create::kinetics::processing::roll_results;
use crate::mods::create::logistics::filter::FilteringBehaviour;
use crate::mods::create::logistics::funnel;
use crate::mods::create::logistics::inventory::{
    self, ItemHandler, can_stack, extract_from_slot, insert_into_slot,
};
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;

pub const BASIN: &str = "create:basin";

/// The slots of `inputInventory` and of `outputInventory`.
const SLOTS: usize = 9;
/// `SmartBlockEntity.lazyTickRate` default.
const LAZY_TICK_RATE: i32 = 10;
/// `recipeBackupCheck`: lazy ticks a basin waits before it tells its
/// operator of contents that stayed the same.
const RECIPE_BACKUP_CHECK: i32 = 20;
/// `Iterate.horizontalDirections`.
const HORIZONTAL: [BlockDirection; 4] = [
    BlockDirection::North,
    BlockDirection::East,
    BlockDirection::South,
    BlockDirection::West,
];

/// What a basin keeps of its inventories and its spoutput.
struct BasinState {
    /// `inputInventory`, a `BasinInventory`.
    input: Vec<ItemStack>,
    /// `outputInventory`: only the basin itself puts stacks into it.
    output: Vec<ItemStack>,
    /// `disabledSpoutputs`.
    disabled: Vec<BlockDirection>,
    /// `preferredSpoutput`.
    preferred: Option<BlockDirection>,
    /// `spoutputBuffer` (`Overflow`).
    overflow: Vec<ItemStack>,
    contents_changed: bool,
    /// `recipeBackupCheck`.
    recipe_backup_check: i32,
}

impl BasinState {
    /// The slot `slot` of `CombinedInvWrapper(inputInventory, outputInventory)`.
    fn slot_mut(&mut self, slot: usize) -> Option<&mut ItemStack> {
        if slot < SLOTS {
            self.input.get_mut(slot)
        } else {
            self.output.get_mut(slot - SLOTS)
        }
    }
}

impl Default for BasinState {
    fn default() -> Self {
        Self {
            input: vec![ItemStack::EMPTY.clone(); SLOTS],
            output: vec![ItemStack::EMPTY.clone(); SLOTS],
            disabled: Vec::new(),
            preferred: None,
            overflow: Vec::new(),
            contents_changed: true,
            recipe_backup_check: RECIPE_BACKUP_CHECK,
        }
    }
}

/// Create's `BasinBlockEntity`.
///
/// Nine item slots in, nine out, two 1000 mB input fluid tanks, two 1000 mB
/// output fluid tanks, a spoutput face its results leave by, and the filter
/// the machines above it respect.
pub struct BasinBlockEntity {
    position: BlockPos,
    state: Mutex<BasinState>,
    input_tanks: [FluidTank; 2],
    output_tanks: [FluidTank; 2],
    filtering: FilteringBehaviour,
    changed: AtomicBool,
    lazy_counter: AtomicI32,
}

impl BasinBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(BasinState::default()),
            input_tanks: [FluidTank::new(1000), FluidTank::new(1000)],
            output_tanks: [FluidTank::new(1000), FluidTank::new(1000)],
            filtering: FilteringBehaviour::new(),
            changed: AtomicBool::new(false),
            lazy_counter: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let basin = Self::new(position);
        let mut state = basin
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stacks) = nbt
            .get_compound("InputItems")
            .and_then(inventory::read_stacks)
        {
            state.input = resize_to(stacks, SLOTS);
        }
        if let Some(stacks) = nbt
            .get_compound("OutputItems")
            .and_then(inventory::read_stacks)
        {
            state.output = resize_to(stacks, SLOTS);
        }
        state.preferred = nbt.get_string("PreferredSpoutput").and_then(direction_of);
        if let Some(list) = nbt.get_list("DisabledSpoutput") {
            state.disabled = list.iter().filter_map(direction_tag).collect();
        }
        if let Some(list) = nbt.get_list("Overflow") {
            state.overflow = list
                .iter()
                .filter_map(|tag| tag.extract_compound().and_then(ItemStack::read_item_stack))
                .collect();
        }
        drop(state);
        read_tank_list(nbt, "InputTanks", &basin.input_tanks);
        read_tank_list(nbt, "OutputTanks", &basin.output_tanks);
        basin.filtering.read_nbt(nbt);
        basin
    }

    /// Exposes this basin's fluid tanks as an `IFluidHandler`.
    #[must_use]
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        Arc::new(BasinFluidHandler {
            basin: Arc::clone(self),
            world: Arc::clone(world),
        })
    }

    fn all_fluids(&self) -> Vec<FluidStack> {
        self.input_tanks
            .iter()
            .chain(&self.output_tanks)
            .map(FluidTank::fluid)
            .filter(|f| !f.is_empty())
            .collect()
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `BasinBlock.FACING` of the basin's block.
    fn facing(&self, world: &World) -> BlockDirection {
        facing(world.get_block_state_id(&self.position)).unwrap_or(BlockDirection::Down)
    }

    /// `isEmpty`: both items and fluids empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .input
            .iter()
            .chain(&state.output)
            .all(ItemStack::is_empty)
            && self
                .input_tanks
                .iter()
                .chain(&self.output_tanks)
                .all(|t| t.fluid().is_empty())
    }

    /// `canContinueProcessing`: nothing is waiting to leave the spoutput.
    #[must_use]
    pub fn can_continue_processing(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .overflow
            .is_empty()
    }

    /// `notifyChangeOfContents`.
    pub fn contents_changed(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contents_changed = true;
    }

    /// The input and the output slots, as `itemCapability` shows them: a
    /// recipe's ingredients are taken from both.
    fn contents(&self) -> Vec<ItemStack> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.input.iter().chain(&state.output).cloned().collect()
    }

    /// `BasinRecipe.match`: the filter takes the recipe's result, and the
    /// basin's contents can run it.
    pub(super) fn matches(&self, world: &Arc<World>, recipe: &OperatingRecipe) -> bool {
        let first = match recipe {
            OperatingRecipe::Processing(recipe) => recipe
                .results
                .first()
                .map_or_else(|| ItemStack::EMPTY.clone(), |(stack, _)| stack.clone()),
            OperatingRecipe::Crafting(recipe) => recipe.result.clone(),
        };
        self.filtering.test(&first) && self.apply(world, recipe, true)
    }

    /// `BasinRecipe.apply`: takes one item per ingredient from the input and
    /// the output, and leaves the results; `test` only asks whether it could.
    pub(super) fn apply(&self, world: &Arc<World>, recipe: &OperatingRecipe, test: bool) -> bool {
        let facing = self.facing(world);
        let heat = heat_level_of(world, &self.position.down());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (outputs, fluid_inputs, fluid_outputs) = match recipe {
            OperatingRecipe::Processing(recipe) => {
                if !recipe.heat.test_blaze_burner(heat) {
                    return false;
                }
                (
                    roll_results(recipe),
                    &recipe.fluid_ingredients[..],
                    &recipe.fluid_results[..],
                )
            }
            OperatingRecipe::Crafting(recipe) => (vec![recipe.result.clone()], &[][..], &[][..]),
        };
        for simulate in [true, false] {
            if !simulate && test {
                return true;
            }
            // What the simulated pass already counted on, per slot.
            let mut taken = [0u8; SLOTS * 2];
            for ingredient in recipe.ingredients() {
                let mut found = false;
                for (slot, taken_here) in taken.iter_mut().enumerate() {
                    let Some(stack) = state.slot_mut(slot) else {
                        continue;
                    };
                    if stack.is_empty() || (simulate && *taken_here >= stack.item_count) {
                        continue;
                    }
                    if !ingredient.takes(stack) {
                        continue;
                    }
                    if !simulate {
                        stack.decrement(1);
                    }
                    *taken_here += 1;
                    found = true;
                    break;
                }
                if !found {
                    return false;
                }
            }
            // Match & consume fluid ingredients from output then input tanks.
            let mut fluid_taken = [0i32; 4];
            for fluid_ing in fluid_inputs {
                let mut found = false;
                for (idx, taken) in fluid_taken.iter_mut().enumerate() {
                    let tank = if idx < 2 {
                        &self.output_tanks[idx]
                    } else {
                        &self.input_tanks[idx - 2]
                    };
                    let cur = tank.fluid();
                    let avail = cur.amount - *taken;
                    if !cur.is_empty()
                        && avail >= fluid_ing.amount
                        && fluid_ing.fluids.iter().any(|&f| cur.matches_id(f))
                    {
                        if !simulate {
                            let _ = tank.drain(fluid_ing.amount, false);
                        }
                        *taken += fluid_ing.amount;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return false;
                }
            }
            if !accept_outputs(&mut state, self.position, facing, world, &outputs, simulate) {
                return false;
            }
            if !accept_fluid_outputs(&self.output_tanks, fluid_outputs, simulate) {
                return false;
            }
        }
        drop(state);
        self.changed.store(true, Ordering::Relaxed);
        true
    }

    /// `BasinBlockEntity.onWrenched`.
    fn wrenched(&self, world: &Arc<World>, face: BlockDirection) {
        let current = self.facing(world);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.disabled.retain(|side| *side != face);
        if current == face {
            if state.preferred == Some(face) {
                state.preferred = None;
            }
            state.disabled.push(face);
        } else {
            state.preferred = Some(face);
        }
        drop(state);
        self.update_spoutput(world);
    }

    /// `updateSpoutput`: the face the results leave by follows what can be
    /// fed beside the block below, the preferred face and the disabled ones;
    /// what the output holds then leaves a sideways face.
    fn update_spoutput(&self, world: &Arc<World>) {
        let current = self.facing(world);
        let (preferred, disabled) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.preferred, state.disabled.clone())
        };
        let mut new_facing = BlockDirection::Down;
        for side in HORIZONTAL {
            if can_output_to(world, &self.position, side) && !disabled.contains(&side) {
                new_facing = side;
            }
        }
        if let Some(preferred) = preferred
            && preferred != BlockDirection::Up
            && can_output_to(world, &self.position, preferred)
        {
            new_facing = preferred;
        }
        if new_facing == current {
            return;
        }
        let state_id = world.get_block_state_id(&self.position);
        let block = Block::from_state_id(state_id);
        world.set_block_state(
            &self.position,
            set_props(block, state_id, &[("facing", direction_name(new_facing))]),
            BlockFlags::NOTIFY_ALL,
        );
        if new_facing.to_axis() != Axis::Y {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slot in 0..SLOTS {
                let extracted = extract_from_slot(&mut state.output, slot, u8::MAX, true);
                if extracted.is_empty()
                    || !accept_outputs(
                        &mut state,
                        self.position,
                        new_facing,
                        world,
                        std::slice::from_ref(&extracted),
                        true,
                    )
                {
                    continue;
                }
                let extracted = extract_from_slot(&mut state.output, slot, u8::MAX, false);
                if !extracted.is_empty() {
                    accept_outputs(
                        &mut state,
                        self.position,
                        new_facing,
                        world,
                        std::slice::from_ref(&extracted),
                        false,
                    );
                }
            }
            state.contents_changed = true;
        }
        self.contents_changed();
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `tryClearingSpoutputOverflow`: what waits in the spoutput drops when
    /// the basin faces down, or goes into the inventory it faces.
    fn clear_spoutput_overflow(&self, world: &Arc<World>) {
        let facing = self.facing(world);
        let mut dropped = Vec::new();
        let mut changed = false;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.overflow.is_empty() {
            return;
        }
        if facing == BlockDirection::Down {
            dropped = std::mem::take(&mut state.overflow);
            changed = true;
        } else {
            let target = self.position.down().offset(facing.to_offset());
            let handler = inventory::handler_at(world, &target);
            let filter = funnel::funnel_at(world, &target);
            let state_id = world.get_block_state_id(&target);
            let mut kept = Vec::new();
            for stack in state.overflow.drain(..) {
                let Some(handler) = &handler else {
                    kept.push(stack);
                    continue;
                };
                let same = |stack: &ItemStack, remainder: &ItemStack| {
                    remainder.item_count == stack.item_count
                };
                if same(
                    &stack,
                    &inventory::insert_stacked(handler.as_ref(), &stack, true),
                ) || filter
                    .as_ref()
                    .is_some_and(|funnel| !funnel.accepts(state_id, &stack))
                {
                    kept.push(stack);
                    continue;
                }
                changed = true;
                let remainder = inventory::insert_stacked(handler.as_ref(), &stack, false);
                if !remainder.is_empty() {
                    let mut left = stack;
                    left.item_count = remainder.item_count;
                    kept.push(left);
                }
            }
            state.overflow = kept;
        }
        drop(state);
        let at = self.position.to_centered_f64();
        for stack in dropped {
            world.drop_stack_at(at, Vector3::default(), stack);
        }
        if changed {
            self.contents_changed();
            self.changed.store(true, Ordering::Relaxed);
        }
    }

    /// `BasinBlock.useItemOn` with an empty hand: everything goes to the
    /// player, and the operator looks at the basin again (`onEmptied`).
    fn take_contents(&self, world: &Arc<World>, player: &Arc<Player>) {
        let mut taken = Vec::new();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let BasinState { input, output, .. } = &mut *state;
        for stack in input.iter_mut().chain(output.iter_mut()) {
            if !stack.is_empty() {
                taken.push(std::mem::replace(stack, ItemStack::EMPTY.clone()));
            }
        }
        drop(state);
        if taken.is_empty() {
            return;
        }
        for stack in taken {
            offer_or_drop_stack(player.as_ref(), stack);
        }
        world.play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Players,
            &self.position.to_centered_f64(),
            0.2,
            1.0 + rand::random::<f32>(),
        );
        // `onEmptied`
        if let Some(operator) = self.operator(world)
            && let Some(operator) = operator.basin_operator()
        {
            operator.basin_removed();
        }
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `getOperator`: the machine two above the basin.
    fn operator(&self, world: &Arc<World>) -> Option<Arc<dyn BlockEntity>> {
        let entity = world.get_block_entity(&self.position.up().up())?;
        entity.basin_operator()?;
        Some(entity)
    }
}

/// `BasinBlockEntity.acceptOutputs`: the results fit the output inventory
/// when the basin faces down, and have somewhere to go otherwise.
fn accept_outputs(
    state: &mut BasinState,
    position: BlockPos,
    facing: BlockDirection,
    world: &Arc<World>,
    outputs: &[ItemStack],
    simulate: bool,
) -> bool {
    if facing != BlockDirection::Down {
        let target = position.down().offset(facing.to_offset());
        if !outputs.is_empty() && inventory::handler_at(world, &target).is_none() {
            return false;
        }
        if !simulate {
            state.overflow.extend(outputs.iter().cloned());
        }
        return true;
    }
    for stack in outputs {
        if !insert_stacked_into_basin(&mut state.output, stack, simulate).is_empty() {
            return false;
        }
    }
    true
}

/// Inserts fluid results into the basin's 2 output tanks (enforcing variety).
fn accept_fluid_outputs(
    output_tanks: &[FluidTank; 2],
    results: &[mods::FluidResult],
    simulate: bool,
) -> bool {
    let mut sim_filled = [0i32; 2];
    for res in results {
        let stack = FluidStack::new(res.id, res.amount);
        // Prefer tank already holding same fluid, else first empty tank.
        let target = output_tanks
            .iter()
            .position(|t| t.fluid().same_fluid(&stack))
            .or_else(|| output_tanks.iter().position(|t| t.fluid().is_empty()));
        let Some(idx) = target else {
            return false;
        };
        let tank = &output_tanks[idx];
        let space = tank.capacity() - tank.fluid().amount - sim_filled[idx];
        if space < res.amount {
            return false;
        }
        sim_filled[idx] += res.amount;
        if !simulate {
            let _ = tank.fill(&stack, false);
        }
    }
    true
}

/// `CombinedTankWrapper(outputTank, inputTank)`: inserts into `input_tanks`
/// (enforcing variety), extracts from `output_tanks` then `input_tanks`.
struct BasinFluidHandler {
    basin: Arc<BasinBlockEntity>,
    world: Arc<World>,
}

impl FluidHandler for BasinFluidHandler {
    fn tanks(&self) -> usize {
        4
    }

    fn fluid_in_tank(&self, tank: usize) -> FluidStack {
        match tank {
            0..=1 => self.basin.output_tanks[tank].fluid(),
            2..=3 => self.basin.input_tanks[tank - 2].fluid(),
            _ => FluidStack::EMPTY,
        }
    }

    fn tank_capacity(&self, tank: usize) -> i32 {
        if tank < 4 { 1000 } else { 0 }
    }

    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        if resource.is_empty() {
            return 0;
        }
        let target = self
            .basin
            .input_tanks
            .iter()
            .position(|t| t.fluid().same_fluid(resource))
            .or_else(|| {
                self.basin
                    .input_tanks
                    .iter()
                    .position(|t| t.fluid().is_empty())
            });
        let Some(idx) = target else {
            return 0;
        };
        let filled = self.basin.input_tanks[idx].fill(resource, simulate);
        if !simulate && filled > 0 {
            self.basin.contents_changed();
            self.basin.changed.store(true, Ordering::Relaxed);
            self.basin.sync(&self.world);
        }
        filled
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        for tank in self
            .basin
            .output_tanks
            .iter()
            .chain(&self.basin.input_tanks)
        {
            let out = tank.drain(max_drain, simulate);
            if !out.is_empty() {
                if !simulate {
                    self.basin.contents_changed();
                    self.basin.changed.store(true, Ordering::Relaxed);
                    self.basin.sync(&self.world);
                }
                return out;
            }
        }
        FluidStack::EMPTY
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        for tank in self
            .basin
            .output_tanks
            .iter()
            .chain(&self.basin.input_tanks)
        {
            let out = tank.drain_matching(resource, simulate);
            if !out.is_empty() {
                if !simulate {
                    self.basin.contents_changed();
                    self.basin.changed.store(true, Ordering::Relaxed);
                    self.basin.sync(&self.world);
                }
                return out;
            }
        }
        FluidStack::EMPTY
    }
}

/// `BasinInventory.insertItem`: a stack only goes into the first empty slot,
/// and only when no other slot holds the same item.
fn basin_insert(
    slots: &mut [ItemStack],
    slot: usize,
    stack: &ItemStack,
    simulate: bool,
) -> ItemStack {
    let mut first_free = None;
    for (index, in_slot) in slots.iter().enumerate() {
        if index != slot && can_stack(in_slot, stack) {
            return stack.clone();
        }
        if in_slot.is_empty() && first_free.is_none() {
            first_free = Some(index);
        }
    }
    if slots.get(slot).is_some_and(ItemStack::is_empty) && first_free != Some(slot) {
        return stack.clone();
    }
    insert_into_slot(slots, slot, stack, simulate)
}

/// `ItemHandlerHelper.insertItem` into a `BasinInventory`.
fn insert_into_basin(slots: &mut [ItemStack], stack: &ItemStack, simulate: bool) -> ItemStack {
    let mut remaining = stack.clone();
    for slot in 0..slots.len() {
        if remaining.is_empty() {
            break;
        }
        remaining = basin_insert(slots, slot, &remaining, simulate);
    }
    remaining
}

/// `ItemHandlerHelper.insertItemStacked` into a `BasinInventory`.
fn insert_stacked_into_basin(
    slots: &mut [ItemStack],
    stack: &ItemStack,
    simulate: bool,
) -> ItemStack {
    if stack.is_empty() || !stack.is_stackable() {
        return insert_into_basin(slots, stack, simulate);
    }
    let mut remaining = stack.clone();
    for slot in 0..slots.len() {
        if remaining.is_empty() {
            break;
        }
        if !slots[slot].is_empty() && can_stack(&slots[slot], &remaining) {
            remaining = basin_insert(slots, slot, &remaining, simulate);
        }
    }
    for slot in 0..slots.len() {
        if remaining.is_empty() {
            break;
        }
        if slots[slot].is_empty() {
            remaining = basin_insert(slots, slot, &remaining, simulate);
        }
    }
    remaining
}

/// `BasinBlock.canOutputTo`.
fn can_output_to(world: &Arc<World>, basin_pos: &BlockPos, direction: BlockDirection) -> bool {
    let neighbour = basin_pos.offset(direction.to_offset());
    let output = neighbour.down();
    let state = world.get_block_state_id(&neighbour);
    if let Some(funnel_facing) = funnel::funnel_facing(state) {
        if funnel_facing == direction {
            return false;
        }
    } else if world
        .get_block_state(&neighbour)
        .get_block_collision_shapes()
        .next()
        .is_some()
    {
        return false;
    } else if let Some(entity) = belt::belt_at(world, &output)
        && let Some(belt) = belt::as_belt(&entity)
    {
        return belt.speed() == 0.0 || belt.movement_facing(world) != direction.opposite();
    }
    belt::direct_input_at(world, &output)
        .is_some_and(|input| belt::can_insert_from_side(&input, world, direction))
}

/// `BasinBlockEntity.getHeatLevelOf`: the heat of the block at `position`,
/// from its `blaze` property, or as a passive boiler heater that is lit.
#[must_use]
pub fn heat_level_of(world: &World, position: &BlockPos) -> HeatLevel {
    let (block, state) = world.get_block_and_state(position);
    if let Some(level) = burner::heat_level(state.id) {
        return level;
    }
    let lit = !block.has_tag(&tag::Block::MINECRAFT_CAMPFIRES)
        || block.properties(state.id).is_some_and(|props| {
            props
                .to_props()
                .iter()
                .any(|(key, value)| *key == "lit" && *value == "true")
        });
    if lit && mods::block_has_tag(block, "create:passive_boiler_heaters") {
        HeatLevel::Smouldering
    } else {
        HeatLevel::None
    }
}

fn direction_of(name: &str) -> Option<BlockDirection> {
    let lower = name.to_ascii_lowercase();
    BlockDirection::all()
        .into_iter()
        .find(|side| direction_name(*side) == lower)
}

/// Java `Direction.name()` as `NBTHelper.writeEnum` saves it (`NORTH`, ...).
const fn direction_enum_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Down => "DOWN",
        BlockDirection::Up => "UP",
        BlockDirection::North => "NORTH",
        BlockDirection::South => "SOUTH",
        BlockDirection::West => "WEST",
        BlockDirection::East => "EAST",
    }
}

fn direction_tag(tag: &NbtTag) -> Option<BlockDirection> {
    match tag {
        NbtTag::String(name) => direction_of(name),
        _ => None,
    }
}

/// `ItemStackHandler.deserializeNBT` into a handler of `size` slots.
fn resize_to(stacks: Vec<ItemStack>, size: usize) -> Vec<ItemStack> {
    let mut stacks = stacks;
    stacks.resize(size, ItemStack::EMPTY.clone());
    stacks
}

impl ItemHandler for BasinBlockEntity {
    fn slots(&self) -> usize {
        SLOTS * 2
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .slot_mut(slot)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    /// `CombinedInvWrapper.insertItem`: the input takes, the output does not.
    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot >= SLOTS {
            return stack.clone();
        }
        let remainder = basin_insert(&mut state.input, slot, stack, simulate);
        if !simulate && remainder.item_count != stack.item_count {
            state.contents_changed = true;
            self.changed.store(true, Ordering::Relaxed);
        }
        remainder
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stack) = state.slot_mut(slot) else {
            return ItemStack::EMPTY.clone();
        };
        let extracted = extract_from_slot(std::slice::from_mut(stack), 0, amount, simulate);
        if !simulate && !extracted.is_empty() {
            state.contents_changed = true;
            self.changed.store(true, Ordering::Relaxed);
        }
        extracted
    }

    /// `SmartInventory.getSlotLimit`: the slot's stack size.
    fn slot_limit(&self, slot: usize) -> u8 {
        self.stack_in_slot(slot).get_max_stack_size()
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl BlockEntity for BasinBlockEntity {
    /// `BasinBlockEntity.tick`: every lazy tick the spoutput face follows
    /// its neighbours and, now and then, the operator hears of what stayed;
    /// the spoutput is cleared, and a change of contents reaches the
    /// operator and the basin above.
    fn tick(&self, world: &Arc<World>) {
        let next = self.lazy_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if next >= LAZY_TICK_RATE {
            self.lazy_counter.store(0, Ordering::Relaxed);
            self.update_spoutput(world);
            let recount = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let countdown = state.recipe_backup_check;
                state.recipe_backup_check -= 1;
                countdown <= 0 && {
                    state.recipe_backup_check = RECIPE_BACKUP_CHECK;
                    !state
                        .input
                        .iter()
                        .chain(&state.output)
                        .all(ItemStack::is_empty)
                }
            };
            if recount {
                self.contents_changed();
            }
        }
        self.clear_spoutput_overflow(world);
        let changed = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut state.contents_changed)
        };
        if !changed {
            self.flush(world);
            return;
        }
        if let Some(operator) = self.operator(world)
            && let Some(operator) = operator.basin_operator()
        {
            operator.schedule_basin_update();
        }
        // A basin that feeds another sideways is heard by that one.
        for side in HORIZONTAL {
            let above = self.position.up().offset(side.to_offset());
            if facing(world.get_block_state_id(&above)) == Some(side.opposite())
                && let Some(basin) = basin_at(world, &above)
            {
                basin.contents_changed();
            }
        }
        self.flush(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut input = NbtCompound::new();
        inventory::write_stacks(&state.input, &mut input);
        nbt.put_compound("InputItems", input);
        let mut output = NbtCompound::new();
        inventory::write_stacks(&state.output, &mut output);
        nbt.put_compound("OutputItems", output);
        if let Some(preferred) = state.preferred {
            nbt.put_string(
                "PreferredSpoutput",
                direction_enum_name(preferred).to_owned(),
            );
        }
        nbt.put_list(
            "DisabledSpoutput",
            state
                .disabled
                .iter()
                .map(|side| NbtTag::String(direction_enum_name(*side).into()))
                .collect(),
        );
        nbt.put_list(
            "Overflow",
            state
                .overflow
                .iter()
                .map(|stack| {
                    let mut item = NbtCompound::new();
                    stack.write_item_stack(&mut item);
                    NbtTag::Compound(item)
                })
                .collect(),
        );
        drop(state);
        write_tank_list(nbt, "InputTanks", &self.input_tanks);
        write_tank_list(nbt, "OutputTanks", &self.output_tanks);
        self.filtering.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        BASIN
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `destroy`: what it holds drops, with the filter.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let at = position.to_centered_f64();
        let stacks = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut state.input)
                .into_iter()
                .chain(std::mem::take(&mut state.output))
                .chain(std::mem::take(&mut state.overflow))
                .filter(|stack| !stack.is_empty())
                .collect::<Vec<_>>()
        };
        for stack in stacks {
            world.drop_stack_at(at, Vector3::default(), stack);
        }
        self.filtering.destroy(world, position);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl BasinBlockEntity {
    /// `sendData`: tells the clients of what changed since the last tick.
    fn flush(&self, world: &Arc<World>) {
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
    }
}

/// The basin block entity at `position`.
#[must_use]
pub fn basin_at(world: &World, position: &BlockPos) -> Option<Arc<BasinBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `BasinBlock.isBasin`.
#[must_use]
pub fn is_basin(world: &World, position: &BlockPos) -> bool {
    basin_at(world, position).is_some()
}

/// Whether the block entity at `position` is a machine that runs recipes on
/// the basin below it.
#[must_use]
pub fn is_operator(world: &World, position: &BlockPos) -> bool {
    world
        .get_block_entity(position)
        .is_some_and(|entity| entity.basin_operator().is_some())
}

/// `ItemHelper.calcRedstoneFromInventory` of the input inventory.
fn comparator_input(basin: &BasinBlockEntity) -> u8 {
    let state = basin
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut filled = 0;
    let mut load = 0.0f32;
    for stack in &state.input {
        if stack.is_empty() {
            continue;
        }
        filled += 1;
        load += f32::from(stack.item_count) / f32::from(stack.get_max_stack_size());
    }
    (load / SLOTS as f32 * 14.0).floor() as u8 + u8::from(filled > 0)
}

/// Create's `BasinBlock`.
pub struct BasinBlock;

impl BlockMetadata for BasinBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[BASIN])
    }
}

impl BlockBehaviour for BasinBlock {
    /// `onPlace`: a basin placed under another tells it of its neighbour.
    fn placed(&self, args: PlacedArgs<'_>) {
        if let Some(basin) = basin_at(args.world, &args.position.up()) {
            basin.contents_changed();
        }
    }

    /// `canSurvive`: no machine stands right on top of a basin.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.world
            .is_none_or(|world| !is_operator(world, &args.position.up()))
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let Some(basin) = basin_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        basin.take_contents(args.world, args.player);
        BlockActionResult::Success
    }

    /// `IWrenchable.onWrenched` and bucket/bottle fluid interaction.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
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
            let Some(basin) = basin_at(args.world, args.position) else {
                return BlockActionResult::PassToDefaultBlockAction;
            };
            basin.wrenched(args.world, *args.hit.face);
            return BlockActionResult::Success;
        }
        let Some(basin) = basin_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let handler = basin.fluid_handler(args.world);
        if let Some((fluid, empty_container)) = fluid_from_item(args.item_stack)
            && handler.fill(&fluid, true) >= fluid.amount
        {
            let _ = handler.fill(&fluid, false);
            if args.player.gamemode.load() != pumpkin_util::GameMode::Creative {
                if args.item_stack.item_count == 1 {
                    *args.item_stack = empty_container;
                } else {
                    args.item_stack.decrement(1);
                    offer_or_drop_stack(args.player.as_ref(), empty_container);
                }
            }
            return BlockActionResult::Success;
        }
        for i in 0..handler.tanks() {
            let stored = handler.fluid_in_tank(i);
            if let Some((filled_item, cost)) = fill_item_with_fluid(args.item_stack, &stored) {
                let _ = handler.drain_matching(&FluidStack::new(&stored.id, cost), false);
                if args.player.gamemode.load() != pumpkin_util::GameMode::Creative {
                    if args.item_stack.item_count == 1 {
                        *args.item_stack = filled_item;
                    } else {
                        args.item_stack.decrement(1);
                        offer_or_drop_stack(args.player.as_ref(), filled_item);
                    }
                }
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// The filter slot on the basin's side, tapped through the client's
    /// value box.
    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(basin) = basin_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if basin
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            basin.contents_changed();
            basin.changed.store(true, Ordering::Relaxed);
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(basin) = basin_at(args.world, args.position) else {
            return;
        };
        if basin
            .filtering
            .set_value_settings(args.world, args.position, args.settings)
        {
            basin.contents_changed();
            basin.changed.store(true, Ordering::Relaxed);
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        basin_at(args.world, args.position).map(|basin| comparator_input(&basin))
    }

    /// `updateEntityAfterFallOn`: an item entity that lands on the basin goes
    /// into its input.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        stop_vertical_movement_after_fall(args.entity);
        let world = args.entity.get_entity().world.load_full();
        let at = args.entity.get_entity().block_pos.load();
        if Block::from_state_id(world.get_block_state_id(&at)).name != BASIN {
            return;
        }
        let Some(basin) = basin_at(&world, &at) else {
            return;
        };
        let Some(item) = args.entity.cast_any().downcast_ref::<ItemEntity>() else {
            return;
        };
        let mut stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let taken = stack.clone();
        let remainder = insert_into_basin(
            &mut basin
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .input,
            &taken,
            false,
        );
        if remainder.is_empty() {
            drop(stack);
            args.entity.get_entity().remove();
        } else {
            *stack = remainder;
        }
        basin.contents_changed();
        basin.changed.store(true, Ordering::Relaxed);
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// One thing a recipe takes a single item of: an ingredient's item set, or a
/// crafting recipe's ingredient.
enum Ingredient<'a> {
    Items(&'a [&'static Item]),
    Recipe(&'a OwnedRecipeIngredient),
}

impl Ingredient<'_> {
    fn takes(&self, stack: &ItemStack) -> bool {
        match self {
            Self::Items(items) => items.contains(&stack.item),
            Self::Recipe(ingredient) => ingredient.match_item(stack.item),
        }
    }
}

/// A crafting recipe a machine above a basin runs: one item per ingredient,
/// and its result.
#[derive(Clone)]
pub(super) struct CraftingRecipe {
    ingredients: Vec<OwnedRecipeIngredient>,
    result: ItemStack,
}

/// A recipe a machine above a basin runs on what the basin holds.
#[derive(Clone)]
pub(super) enum OperatingRecipe {
    /// `create:compacting` or `create:mixing`.
    Processing(&'static ProcessingRecipe),
    Crafting(CraftingRecipe),
}

impl OperatingRecipe {
    /// `getProcessingDuration`, which the mixer reads; 0 of a crafting recipe.
    pub(super) const fn duration(&self) -> u32 {
        match self {
            Self::Processing(recipe) => recipe.time,
            Self::Crafting(_) => 0,
        }
    }

    fn ingredients(&self) -> Vec<Ingredient<'_>> {
        match self {
            Self::Processing(recipe) => recipe
                .ingredients
                .iter()
                .map(|slot| Ingredient::Items(&slot[..]))
                .collect(),
            Self::Crafting(recipe) => recipe.ingredients.iter().map(Ingredient::Recipe).collect(),
        }
    }
}

/// The recipes `machine` runs on the contents of `basin`, as
/// `BasinOperatingBlockEntity.getMatchingRecipes` finds them: those the
/// basin's items can supply, the most ingredients first.
pub(super) fn matching_recipes(
    world: &Arc<World>,
    basin: &BasinBlockEntity,
    machine: BasinMachine,
) -> Vec<OperatingRecipe> {
    let items = basin.contents();
    let fluids = basin.all_fluids();
    let has_item = |takes: &dyn Fn(&Item) -> bool| {
        items
            .iter()
            .any(|stack| !stack.is_empty() && takes(stack.item))
    };
    let has_fluid = |ing: &mods::FluidIngredient| fluids.iter().any(|f| f.matches_ingredient(ing));
    let mut list = Vec::new();
    let kind = match machine {
        BasinMachine::Press => "create:compacting",
        BasinMachine::Mixer => "create:mixing",
    };
    for recipe in pumpkin_data::mods::all_processing_recipes() {
        if recipe.kind == kind
            && (!recipe.ingredients.is_empty() || !recipe.fluid_ingredients.is_empty())
            && (!recipe.results.is_empty() || !recipe.fluid_results.is_empty())
            && recipe
                .ingredients
                .iter()
                .all(|slot| !slot.is_empty() && has_item(&|item| slot.contains(&item)))
            && recipe.fluid_ingredients.iter().all(has_fluid)
        {
            list.push(OperatingRecipe::Processing(recipe));
        }
    }
    if let Some(server) = world.server.upgrade() {
        server.recipe_manager.with_recipes(|recipes| {
            list.extend(
                recipes
                    .iter()
                    .filter_map(|recipe| crafting_recipe(recipe, machine))
                    .filter(|candidate| {
                        candidate
                            .ingredients
                            .iter()
                            .all(|ingredient| has_item(&|item| ingredient.match_item(item)))
                    })
                    .map(OperatingRecipe::Crafting),
            );
        });
    }
    list.sort_by_key(|recipe| std::cmp::Reverse(recipe.ingredients().len()));
    list
}

/// `BasinOperatingBlockEntity.matchStaticFilters`, as it takes a crafting
/// recipe: the press takes shaped squares of one ingredient, the mixer
/// shapeless recipes with more than one; `AllRecipeTypes.shouldIgnoreInAutomation`.
fn crafting_recipe(recipe: &DynamicRecipe, machine: BasinMachine) -> Option<CraftingRecipe> {
    let DynamicRecipe::Crafting(crafting) = recipe else {
        return None;
    };
    let (shaped, ingredients, result) = match crafting {
        OwnedCraftingRecipe::Shaped {
            key,
            pattern,
            result,
            ..
        } => (
            true,
            pattern
                .iter()
                .flat_map(|row| row.chars())
                .map(|symbol| {
                    key.iter().find(|(k, _)| *k == symbol).map_or_else(
                        || OwnedRecipeIngredient::OneOf(Vec::new()),
                        |(_, v)| v.clone(),
                    )
                })
                .collect(),
            result,
        ),
        OwnedCraftingRecipe::Shapeless {
            ingredients,
            result,
            ..
        } => (false, ingredients.clone(), result),
    };
    let square = compressible(&ingredients);
    let takes = match (machine, shaped) {
        (BasinMachine::Press, true) => square,
        (BasinMachine::Mixer, false) => ingredients.len() > 1 && !square,
        _ => false,
    };
    let manual_only = recipe
        .recipe_id()
        .is_some_and(|id| id.ends_with("_manual_only"));
    if !takes || manual_only {
        return None;
    }
    Some(CraftingRecipe {
        ingredients,
        result: ItemStack::new(result.count, Item::from_registry_key(&result.item_id)?),
    })
}

/// `MechanicalPressBlockEntity.canCompress`: four or nine of one ingredient.
fn compressible(ingredients: &[OwnedRecipeIngredient]) -> bool {
    matches!(ingredients.len(), 4 | 9)
        && ingredients
            .iter()
            .all(|other| same_ingredients(&ingredients[0], other))
}

/// `ItemHelper.matchIngredients`: two ingredients naming the same items.
fn same_ingredients(a: &OwnedRecipeIngredient, b: &OwnedRecipeIngredient) -> bool {
    match (a, b) {
        (
            OwnedRecipeIngredient::Simple(a) | OwnedRecipeIngredient::Tagged(a),
            OwnedRecipeIngredient::Simple(b) | OwnedRecipeIngredient::Tagged(b),
        ) => a == b,
        (OwnedRecipeIngredient::OneOf(a), OwnedRecipeIngredient::OneOf(b)) => a == b,
        _ => false,
    }
}
