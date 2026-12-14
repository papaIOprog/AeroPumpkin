//! Create's `ProcessingInventory` and what a processing recipe does to it.
//! `C:` is `com.simibubi.create.content.processing.recipe`.

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::ProcessingRecipe;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;

/// The slots of a `ProcessingInventory`.
pub(super) const SLOTS: usize = 32;

/// `ProcessingInventory`: items only ever enter the first slot, and how
/// long the one there has been taking.
#[derive(Clone)]
pub(super) struct ProcessingInventory {
    pub(super) stacks: Vec<ItemStack>,
    pub(super) remaining_time: f32,
    pub(super) recipe_duration: f32,
    pub(super) applied_recipe: bool,
}

impl ProcessingInventory {
    pub(super) fn new() -> Self {
        Self {
            stacks: vec![ItemStack::EMPTY.clone(); SLOTS],
            remaining_time: -1.0,
            recipe_duration: 0.0,
            applied_recipe: false,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.stacks.iter().all(ItemStack::is_empty)
    }

    /// `clear`: the stacks, and what was remembered of processing them.
    pub(super) fn clear(&mut self) {
        for stack in &mut self.stacks {
            *stack = ItemStack::EMPTY.clone();
        }
        self.remaining_time = 0.0;
        self.recipe_duration = 0.0;
        self.applied_recipe = false;
    }

    /// `ItemStackHandler.serializeNBT` with `ProcessingInventory`'s.
    pub(super) fn nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_int("Size", SLOTS as i32);
        let mut items = Vec::new();
        for (slot, stack) in self.stacks.iter().enumerate() {
            if stack.is_empty() {
                continue;
            }
            let mut item = NbtCompound::new();
            item.put_int("Slot", slot as i32);
            stack.write_item_stack(&mut item);
            items.push(NbtTag::Compound(item));
        }
        nbt.put_list("Items", items);
        nbt.put_float("ProcessingTime", self.remaining_time);
        nbt.put_float("RecipeTime", self.recipe_duration);
        nbt.put_bool("AppliedRecipe", self.applied_recipe);
        nbt
    }

    /// The same, read back.
    pub(super) fn from_nbt(nbt: &NbtCompound) -> Self {
        let mut inventory = Self::new();
        if let Some(items) = nbt.get_list("Items") {
            for tag in items {
                let Some(item) = tag.extract_compound() else {
                    continue;
                };
                // NeoForge writes the slot as an int; a byte reads the same.
                let slot = item
                    .get_int("Slot")
                    .or_else(|| item.get_byte("Slot").map(i32::from))
                    .unwrap_or(0);
                if usize::try_from(slot).is_ok_and(|slot| slot < SLOTS)
                    && let Some(stack) = ItemStack::read_item_stack(item)
                {
                    inventory.stacks[slot as usize] = stack;
                }
            }
        }
        inventory.remaining_time = nbt.get_float("ProcessingTime").unwrap_or(0.0);
        inventory.recipe_duration = nbt.get_float("RecipeTime").unwrap_or(0.0);
        inventory.applied_recipe = nbt.get_bool("AppliedRecipe").unwrap_or(false);
        if inventory.is_empty() {
            inventory.applied_recipe = false;
        }
        inventory
    }
}

/// `applyRecipe` of the saw and the crushing wheel: every item in the
/// first slot turns into `recipe`'s rolls, which take the slots after it.
/// Crafting remainders are not kept.
pub(super) fn apply_recipe(inventory: &mut ProcessingInventory, recipe: &ProcessingRecipe) {
    let rolls = inventory.stacks[0].item_count;
    for stack in &mut inventory.stacks {
        *stack = ItemStack::EMPTY.clone();
    }
    let mut list: Vec<ItemStack> = Vec::new();
    for _ in 0..rolls {
        for (stack, chance) in &recipe.results {
            if let Some(rolled) = roll_output(stack, *chance) {
                add_to_list(rolled, &mut list);
            }
        }
    }
    for (slot, stack) in list.iter().enumerate().take(SLOTS - 1) {
        inventory.stacks[slot + 1] = stack.clone();
    }
}

/// `ProcessingRecipe.rollResults`: each of the recipe's outputs rolled once,
/// the empty rolls left out.
pub(in crate::mods::create) fn roll_results(recipe: &ProcessingRecipe) -> Vec<ItemStack> {
    recipe
        .results
        .iter()
        .filter_map(|(stack, chance)| roll_output(stack, *chance))
        .collect()
}

/// `ProcessingOutput.rollOutput`: each of the stack's items comes out with
/// `chance`.
fn roll_output(stack: &ItemStack, chance: f32) -> Option<ItemStack> {
    if chance >= 1.0 {
        return Some(stack.clone());
    }
    let mut count = stack.item_count;
    for _ in 0..stack.item_count {
        if rand::random::<f32>() > chance {
            count -= 1;
        }
    }
    (count > 0).then(|| stack.copy_with_count(count))
}

/// `RecipeApplier.applyRecipeOn` for a processing recipe: one roll of the
/// outputs per item in `stack_in`, the rolls of one item stacked together.
/// What a press leaves. Crafting remainders are not kept, as in the saw and
/// the crushing wheel.
pub(in crate::mods::create) fn apply_recipe_on(
    stack_in: &ItemStack,
    recipe: &ProcessingRecipe,
) -> Vec<ItemStack> {
    let mut stacks = Vec::new();
    for _ in 0..stack_in.item_count {
        for stack in roll_results(recipe) {
            add_to_list(stack, &mut stacks);
        }
    }
    stacks
}

/// `ItemHelper.multipliedOutput`: the recipe's result once per item of
/// `stack_in`, split at the stack size.
pub(in crate::mods::create) fn multiplied_output(
    stack_in: &ItemStack,
    out: &ItemStack,
) -> Vec<ItemStack> {
    let mut stacks = Vec::new();
    if out.is_empty() {
        return stacks;
    }
    let mut remaining = i32::from(stack_in.item_count) * i32::from(out.item_count);
    while remaining > 0 {
        let part = remaining.min(i32::from(out.get_max_stack_size())) as u8;
        stacks.push(out.copy_with_count(part));
        remaining -= i32::from(part);
    }
    stacks
}

/// `ItemHelper.addToList`: what fits goes to the stacks of the same item
/// first.
fn add_to_list(mut stack: ItemStack, list: &mut Vec<ItemStack>) {
    for existing in list.iter_mut() {
        if existing.are_items_and_components_equal(&stack) {
            let transferred =
                (existing.get_max_stack_size() - existing.item_count).min(stack.item_count);
            existing.increment(transferred);
            stack.decrement(transferred);
        }
    }
    if stack.item_count > 0 {
        list.push(stack);
    }
}

#[cfg(test)]
mod tests {
    use super::{ProcessingInventory, SLOTS, add_to_list, apply_recipe};
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;
    use pumpkin_data::mods::HeatCondition;
    use pumpkin_data::mods::ProcessingRecipe;

    #[test]
    fn a_recipe_turns_every_item_of_the_first_slot_into_results() {
        let recipe = ProcessingRecipe {
            id: "create:crushing/test",
            kind: "create:crushing",
            ingredients: vec![vec![&Item::COBBLESTONE].into_boxed_slice()].into_boxed_slice(),
            fluid_ingredients: Vec::new().into_boxed_slice(),
            results: vec![(ItemStack::new(1, &Item::GRAVEL), 1.0)].into_boxed_slice(),
            fluid_results: Vec::new().into_boxed_slice(),
            time: 100,
            heat: HeatCondition::None,
            has_fluids: false,
            keep_held_item: false,
        };
        let mut inventory = ProcessingInventory::new();
        inventory.stacks[0] = ItemStack::new(3, &Item::COBBLESTONE);
        apply_recipe(&mut inventory, &recipe);
        assert!(inventory.stacks[0].is_empty());
        assert!(inventory.stacks[1].are_equal(&ItemStack::new(3, &Item::GRAVEL)));
        assert!(inventory.stacks[2..].iter().all(ItemStack::is_empty));
        assert_eq!(SLOTS, 32);
    }

    #[test]
    fn add_to_list_fills_the_stacks_of_the_same_item_first() {
        let mut list = vec![ItemStack::new(30, &Item::GRAVEL)];
        add_to_list(ItemStack::new(10, &Item::GRAVEL), &mut list);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].item_count, 40);
        add_to_list(ItemStack::new(30, &Item::GRAVEL), &mut list);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].item_count, 64);
        assert_eq!(list[1].item_count, 6);
    }
}
