//! Create's saw: on a wall it cuts what is in front of it, and the tree
//! that stands there; upright it cuts the items put on it. `C:` is
//! `com.simibubi.create.content.kinetics.saw`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::{Axis, OakLeavesLikeProperties};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{
    Block, BlockDirection, BlockState, BlockStateId, FacingExt, HorizontalFacingExt, mods,
};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashSet;

use super::belt;
use super::breaking::{BreakingBlockEntity, Tool, destroy_block_as, entity_inside};
use super::rotation::nearest;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnEntityCollisionArgs, OnPlaceArgs, PathComputationType,
    PlacedArgs, UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;

/// The slots of a `ProcessingInventory`.
const SLOTS: usize = 32;
/// `SawBlockEntity.start`: the time a stack no recipe takes.
const PASSING_TIME: f32 = 10.0;
/// The time the results of a cut take before they leave.
const RESULTS_TIME: f32 = 20.0;
/// Below this time a cut is applied.
const APPLY_BEFORE: f32 = 5.0;
/// `ItemStackHandler.getSlotLimit`.
const SLOT_LIMIT: u8 = 64;

/// `Tree.destroyBlocks`: the particles' chances for the three kinds.
const ATTACHMENT_EFFECT: f32 = 0.031_25;
const LOG_EFFECT: f32 = 0.5;
const LEAF_EFFECT: f32 = 0.125;

/// What a saw keeps of the items on it: Create's `ProcessingInventory`
/// with the rest of `SawBlockEntity`.
pub struct SawState {
    inventory: Mutex<ProcessingInventory>,
    /// `recipeIndex`.
    recipe_index: Mutex<i32>,
    /// `playEvent`: the stack the client is to play the cut sound for,
    /// sent once.
    play_event: Mutex<Option<ItemStack>>,
}

/// `ProcessingInventory`: items only ever enter the first slot, and how
/// long the one there has been cut.
#[derive(Clone)]
struct ProcessingInventory {
    stacks: Vec<ItemStack>,
    remaining_time: f32,
    recipe_duration: f32,
    applied_recipe: bool,
}

impl ProcessingInventory {
    fn new() -> Self {
        Self {
            stacks: vec![ItemStack::EMPTY.clone(); SLOTS],
            remaining_time: -1.0,
            recipe_duration: 0.0,
            applied_recipe: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.stacks.iter().all(ItemStack::is_empty)
    }

    /// `clear`: the stacks, and what the saw remembered of cutting them.
    fn clear(&mut self) {
        for stack in &mut self.stacks {
            *stack = ItemStack::EMPTY.clone();
        }
        self.remaining_time = 0.0;
        self.recipe_duration = 0.0;
        self.applied_recipe = false;
    }

    /// `ItemStackHandler.serializeNBT` with `ProcessingInventory`'s.
    fn nbt(&self) -> NbtCompound {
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
    fn from_nbt(nbt: &NbtCompound) -> Self {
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

impl SawState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inventory: Mutex::new(ProcessingInventory::new()),
            recipe_index: Mutex::new(0),
            play_event: Mutex::new(None),
        }
    }

    pub(crate) fn read(&self, nbt: &NbtCompound) {
        let saved = nbt
            .get_compound("Inventory")
            .cloned()
            .unwrap_or_else(NbtCompound::new);
        *self.lock_inventory() = ProcessingInventory::from_nbt(&saved);
        *self
            .recipe_index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("RecipeIndex").unwrap_or(0);
        *self
            .play_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_compound("PlayEvent")
            .and_then(ItemStack::read_item_stack);
    }

    /// `write`: the inventory, the recipe index, and for a client the
    /// stack to play the cut for.
    pub(super) fn write_nbt(&self, nbt: &mut NbtCompound, client_packet: bool) {
        nbt.put_compound("Inventory", self.lock_inventory().nbt());
        nbt.put_int(
            "RecipeIndex",
            *self
                .recipe_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if !client_packet {
            return;
        }
        let mut play_event = self
            .play_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stack) = play_event.take() {
            let mut event = NbtCompound::new();
            stack.write_item_stack(&mut event);
            nbt.put_compound("PlayEvent", event);
        }
    }

    fn lock_inventory(&self) -> MutexGuard<'_, ProcessingInventory> {
        self.inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `SawBlockEntity.tick`, the part on items: an upright saw cuts what
    /// was put on it and hands the results on.
    pub(super) fn tick(&self, saw: &BreakingBlockEntity, world: &Arc<World>) {
        if !saw.can_process(world) {
            return;
        }
        let speed = saw.speed();
        if speed == 0.0 {
            return;
        }
        let mut inventory = self.lock_inventory();
        if inventory.remaining_time == -1.0 {
            if !inventory.is_empty() && !inventory.applied_recipe {
                let inserted = inventory.stacks[0].clone();
                drop(inventory);
                self.start(world, saw, &inserted);
            }
            return;
        }
        let processing_speed = (speed.abs() / 24.0).clamp(1.0, 128.0);
        inventory.remaining_time -= processing_speed;
        if inventory.remaining_time < APPLY_BEFORE && !inventory.applied_recipe {
            // `applyRecipe` turns the first slot into the rest by the
            // cutting recipes; the saw knows none yet, so the stack stays.
            *self
                .play_event
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(inventory.stacks[0].clone());
            inventory.applied_recipe = true;
            inventory.recipe_duration = RESULTS_TIME;
            inventory.remaining_time = RESULTS_TIME;
            drop(inventory);
            send_data(world, saw);
            return;
        }
        if inventory.remaining_time > 0.0 {
            return;
        }
        inventory.remaining_time = 0.0;
        let movement = item_movement(saw, world, speed);
        let offset = BlockPos::containing(movement.x, movement.y, movement.z).0;
        let movement_facing = nearest(offset);
        let next = saw.position().offset(offset);
        // What the way out takes, takes the results; the belt funnels are
        // not ported.
        if let Some(input) = belt::direct_input_at(world, &next) {
            if belt::can_insert_from_side(&input, world, movement_facing) {
                let mut changed = false;
                for stack in &mut inventory.stacks {
                    if stack.is_empty() {
                        continue;
                    }
                    let remainder = belt::insert_from_side(&input, world, stack, movement_facing);
                    if !ItemStack::are_equal(&remainder, stack) {
                        *stack = remainder;
                        changed = true;
                    }
                }
                drop(inventory);
                if changed {
                    send_data(world, saw);
                }
            }
            return;
        }
        let out_pos =
            saw.position().to_centered_f64() + movement * 0.5 + Vector3::new(0.0, 0.5, 0.0);
        let out_motion = movement * 0.0625 + Vector3::new(0.0, 0.125, 0.0);
        let stacks: Vec<ItemStack> = inventory
            .stacks
            .iter()
            .filter(|stack| !stack.is_empty())
            .cloned()
            .collect();
        inventory.clear();
        drop(inventory);
        for stack in stacks {
            world.drop_stack_at(out_pos, out_motion, stack);
        }
        self.lock_inventory().remaining_time = -1.0;
        send_data(world, saw);
    }

    /// `start`: how long the stack in the first slot takes. The saw knows
    /// no cutting recipes yet, so a stack is passed on in a moment.
    fn start(&self, world: &Arc<World>, saw: &BreakingBlockEntity, _inserted: &ItemStack) {
        let mut inventory = self.lock_inventory();
        inventory.remaining_time = PASSING_TIME;
        inventory.recipe_duration = PASSING_TIME;
        inventory.applied_recipe = false;
        drop(inventory);
        send_data(world, saw);
    }

    /// `SawBlockEntity.insertItem`: an item that fell on an upright saw
    /// with nothing on it is taken, as much as the first slot holds.
    fn insert_item_entity(&self, saw: &BreakingBlockEntity, world: &Arc<World>, item: &ItemEntity) {
        if !saw.can_process(world) || !self.lock_inventory().is_empty() {
            return;
        }
        if !item.get_entity().is_alive() {
            return;
        }
        let mut stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let accepted = stack
            .item_count
            .min(stack.get_max_stack_size())
            .min(SLOT_LIMIT);
        let remainder = stack.item_count - accepted;
        stack.item_count = accepted;
        let mut inventory = self.lock_inventory();
        inventory.clear();
        inventory.stacks[0] = stack.clone();
        drop(inventory);
        self.start(world, saw, &stack);
        let mut held = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if remainder == 0 {
            drop(held);
            item.get_entity().remove();
        } else {
            stack.item_count = remainder;
            *held = stack;
        }
    }

    /// `useItemOn` with nothing in the hand: what the saw holds goes to the
    /// player.
    fn take_stacks(&self, player: &Player, world: &Arc<World>, saw: &BreakingBlockEntity) {
        let mut inventory = self.lock_inventory();
        for stack in &inventory.stacks {
            if !stack.is_empty() {
                offer_or_drop_stack(player, stack.clone());
            }
        }
        inventory.clear();
        drop(inventory);
        send_data(world, saw);
    }

    /// `destroy`: what the saw held falls.
    pub(crate) fn drop_contents(&self, world: &Arc<World>, position: BlockPos) {
        let inventory = self.lock_inventory();
        for stack in &inventory.stacks {
            if !stack.is_empty() {
                world.drop_stack(&position, stack.clone());
            }
        }
    }
}

/// `sendData`: the clients hear of the saw.
fn send_data(world: &Arc<World>, saw: &BreakingBlockEntity) {
    if let Some(entity) = world.get_block_entity(&saw.position()) {
        world.update_block_entity(&entity);
    }
}

/// `onBlockBroken`'s tree: everything the block stood in falls towards
/// the saw (`TreeCutter.findTree` and `Tree.destroyBlocks`).
pub(super) fn cut_tree(world: &Arc<World>, saw: BlockPos, cut: BlockPos, state: BlockStateId) {
    let tree = find_tree(world, cut, state);
    let broken = tree
        .attachments
        .iter()
        .map(|at| (*at, ATTACHMENT_EFFECT))
        .chain(tree.logs.iter().map(|at| (*at, LOG_EFFECT)))
        .chain(tree.leaves.iter().map(|at| (*at, LEAF_EFFECT)));
    for (at, chance) in broken {
        let motion = Vector3::new(
            (cut.0.x - saw.0.x) as f64,
            (cut.0.y - saw.0.y) as f64,
            (cut.0.z - saw.0.z) as f64,
        ) * (f64::from(at.squared_distance(&cut)).sqrt() / 20.0);
        destroy_block_as(world, at, chance, &mut |stack| {
            world.drop_stack_at(at.to_centered_f64(), motion, stack);
        });
    }
}

impl Default for SawState {
    fn default() -> Self {
        Self::new()
    }
}

/// `getItemMovementVec`: the way the cut results leave, by the saw's axis
/// and the sign of its speed.
fn item_movement(saw: &BreakingBlockEntity, world: &World, speed: f32) -> Vector3<f64> {
    let state = world.get_block_state_id(&saw.position());
    let along_x = mods::state_prop(state, "axis_along_first") != Some("true");
    let offset = if speed < 0.0 { -1.0 } else { 1.0 };
    Vector3::new(
        offset * f64::from(u8::from(along_x)),
        0.0,
        -offset * f64::from(u8::from(!along_x)),
    )
}

/// `TreeCutter.isSawable`.
pub(crate) fn is_sawable(block: &Block, _state: &BlockState) -> bool {
    if block.has_tag(&tag::Block::MINECRAFT_SAPLINGS) {
        return false;
    }
    is_log(block)
        || block.has_tag(&tag::Block::MINECRAFT_LEAVES)
        || is_root(block)
        || is_one_of(
            block,
            &[
                &Block::BAMBOO,
                &Block::PUMPKIN,
                &Block::MELON,
                &Block::CACTUS,
                &Block::SUGAR_CANE,
                &Block::KELP_PLANT,
                &Block::KELP,
                &Block::CHORUS_PLANT,
            ],
        )
}

/// Whether `block` is one of `of`.
fn is_one_of(block: &Block, of: &[&Block]) -> bool {
    of.contains(&block)
}

/// `TreeCutter.isLog`.
fn is_log(block: &Block) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_LOGS)
        || mods::block_has_tag(block, "tconstruct:slimy_logs")
        || *block == Block::MUSHROOM_STEM
}

/// `TreeCutter.isRoot`.
fn is_root(block: &Block) -> bool {
    mods::block_has_tag(block, "create:roots")
}

/// `TreeCutter.isLeaf`: a block with a `distance` property that is not the
/// stability one.
fn is_leaf(block: &Block, state: BlockStateId) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_LEAVES)
        || mods::state_props(state)
            .iter()
            .any(|(name, _)| *name == "distance")
}

/// `TreeCutter.getLeafDistance`.
fn leaf_distance(block: &Block, state: BlockStateId) -> i32 {
    if block.has_tag(&tag::Block::MINECRAFT_LEAVES) {
        i32::from(OakLeavesLikeProperties::from_state_id(state).distance)
    } else {
        mods::state_prop(state, "distance")
            .and_then(|distance| distance.parse().ok())
            .unwrap_or(0)
    }
}

/// `TreeCutter.nonDecayingLeafDistance`.
fn non_decaying_leaf_distance(block: &Block) -> i32 {
    if *block == Block::RED_MUSHROOM_BLOCK {
        2
    } else if *block == Block::BROWN_MUSHROOM_BLOCK
        || block.has_tag(&tag::Block::MINECRAFT_WART_BLOCKS)
        || is_one_of(block, &[&Block::WEEPING_VINES, &Block::WEEPING_VINES_PLANT])
    {
        3
    } else {
        -1
    }
}

/// `TreeCutter.isVerticalPlant`.
fn is_vertical_plant(block: &Block) -> bool {
    is_one_of(
        block,
        &[
            &Block::BAMBOO,
            &Block::CACTUS,
            &Block::SUGAR_CANE,
            &Block::KELP_PLANT,
            &Block::KELP,
        ],
    )
}

/// `TreeCutter.isChorus`.
fn is_chorus(block: &Block) -> bool {
    is_one_of(block, &[&Block::CHORUS_PLANT, &Block::CHORUS_FLOWER])
}

/// A tree as `TreeCutter.findTree` found it: what to break, in its order.
#[derive(Debug, Default)]
struct Tree {
    logs: Vec<BlockPos>,
    leaves: Vec<BlockPos>,
    attachments: Vec<BlockPos>,
}

/// `TreeCutter.findTree`: the plant the block that stood at `cut` was
/// part of, read from its state `state` as it is gone by now.
fn find_tree(world: &World, cut: BlockPos, state: BlockStateId) -> Tree {
    let block = Block::from_state_id(state);
    let above = cut.up();
    let mut tree = Tree::default();
    if is_vertical_plant(block) {
        if !is_vertical_plant(world.get_block(&above)) {
            return tree;
        }
        tree.logs.push(above);
        for i in 1..world.dimension.height {
            let at = cut.up_height(i);
            if !is_vertical_plant(world.get_block(&at)) {
                break;
            }
            tree.logs.push(at);
        }
        tree.logs.reverse();
        return tree;
    }
    if is_chorus(block) {
        if !is_chorus(world.get_block(&above)) {
            return tree;
        }
        let mut frontier = VecDeque::from([above]);
        let mut visited = FxHashSet::default();
        while let Some(at) = frontier.pop_front() {
            visited.insert(at);
            tree.logs.push(at);
            for direction in BlockDirection::all() {
                let side = at.offset(direction.to_offset());
                if !visited.contains(&side) && is_chorus(world.get_block(&side)) {
                    frontier.push_back(side);
                }
            }
        }
        tree.logs.reverse();
        return tree;
    }
    if !validate_cut(world, cut) {
        return tree;
    }
    let (mut visited, mut frontier) = find_logs(world, cut, &mut tree);
    visited.clear();
    visited.extend(tree.logs.iter().copied());
    frontier.clear();
    frontier.extend(tree.logs.iter().copied());
    find_leaves(world, cut, &mut tree, &mut visited, &mut frontier);
    tree
}

/// The first search of `TreeCutter.findTree`: the logs of the tree from
/// its 3 by 3 by 2 around the cut upwards, and its roots downwards; what
/// was visited and what is left to look at for the leaves.
fn find_logs(
    world: &World,
    cut: BlockPos,
    tree: &mut Tree,
) -> (FxHashSet<BlockPos>, VecDeque<BlockPos>) {
    let mut visited = FxHashSet::default();
    visited.insert(cut);
    let mut frontier: VecDeque<BlockPos> = BlockPos::between_closed(
        cut.offset(Vector3::new(-1, 0, -1)),
        cut.offset(Vector3::new(1, 1, 1)),
    )
    .collect();
    let mut has_roots = false;
    while let Some(at) = frontier.pop_front() {
        if !visited.insert(at) {
            continue;
        }
        let (block, _) = world.get_block_and_state(&at);
        if is_root(block) {
            has_roots = true;
        } else if !is_log(block) {
            continue;
        }
        tree.logs.push(at);
        for_neighbours(at, &mut visited, 0, 1, &mut |_visited, side| {
            frontier.push_back(side);
        });
    }
    if has_roots {
        find_roots(world, tree, &mut visited, &mut frontier);
    }
    (visited, frontier)
}

/// The roots of the tree, from the logs found downwards.
fn find_roots(
    world: &World,
    tree: &mut Tree,
    visited: &mut FxHashSet<BlockPos>,
    frontier: &mut VecDeque<BlockPos>,
) {
    visited.clear();
    visited.extend(tree.logs.iter().copied());
    frontier.clear();
    frontier.extend(tree.logs.iter().copied());
    let old_logs: FxHashSet<BlockPos> = tree.logs.iter().copied().collect();
    while let Some(at) = frontier.pop_front() {
        let (block, _) = world.get_block_and_state(&at);
        if !is_root(block) {
            continue;
        }
        if !old_logs.contains(&at) {
            tree.logs.push(at);
        }
        for_neighbours(at, visited, -1, 0, &mut |visited, side| {
            if visited.insert(side) {
                frontier.push_back(side);
            }
        });
    }
}

/// The second search of `TreeCutter.findTree`: the leaves around the logs,
/// by their distance to them, and what hangs on the tree.
fn find_leaves(
    world: &World,
    cut: BlockPos,
    tree: &mut Tree,
    visited: &mut FxHashSet<BlockPos>,
    frontier: &mut VecDeque<BlockPos>,
) {
    while let Some(prev) = frontier.pop_front() {
        let (prev_block, prev_state) = world.get_block_and_state(&prev);
        let prev_leaf_distance = if is_leaf(prev_block, prev_state.id) {
            leaf_distance(prev_block, prev_state.id)
        } else {
            0
        };
        for_neighbours(prev, visited, -1, 1, &mut |visited, at| {
            let (block, state) = world.get_block_and_state(&at);
            let relative = at.0.sub(&cut.0);
            if mods::block_has_tag(block, "create:tree_attachments") {
                tree.attachments.push(at);
                visited.insert(at);
                return;
            }
            let horizontal = relative.x.abs().max(relative.z.abs());
            if horizontal <= non_decaying_leaf_distance(block) {
                if visited.insert(at) {
                    tree.leaves.push(at);
                    frontier.push_back(at);
                }
            } else if is_leaf(block, state.id)
                && leaf_distance(block, state.id) > prev_leaf_distance
                && visited.insert(at)
            {
                tree.leaves.push(at);
                frontier.push_back(at);
            }
        });
    }
}

/// `TreeCutter.validateCut`: the block was cut at the bottom of its tree,
/// not through its middle.
fn validate_cut(world: &World, cut: BlockPos) -> bool {
    let mut visited = FxHashSet::default();
    let mut frontier = VecDeque::from([cut, cut.up()]);
    let cut_y = cut.0.y;
    while let Some(at) = frontier.pop_front() {
        let below = at.down();
        visited.insert(at);
        let lower_layer = at.0.y == cut_y;
        let (block, _) = world.get_block_and_state(&at);
        let (below_block, _) = world.get_block_and_state(&below);
        if !(is_log(block) || is_root(block)) {
            continue;
        }
        if !lower_layer && cut != below && (is_log(below_block) || is_root(below_block)) {
            return false;
        }
        for direction in BlockDirection::all() {
            if direction != BlockDirection::Down && (direction != BlockDirection::Up || lower_layer)
            {
                let side = at.offset(direction.to_offset());
                if !visited.contains(&side) {
                    frontier.push_back(side);
                }
            }
        }
    }
    true
}

/// `TreeCutter.forNeighbours`: the 3 by 3 around `at`, on the levels
/// `min_y` to `max_y` of it, that were not visited when their turn comes;
/// `accept` may visit more.
fn for_neighbours(
    at: BlockPos,
    visited: &mut FxHashSet<BlockPos>,
    min_y: i32,
    max_y: i32,
    accept: &mut dyn FnMut(&mut FxHashSet<BlockPos>, BlockPos),
) {
    let from = at.offset(Vector3::new(-1, min_y, -1));
    let to = at.offset(Vector3::new(1, max_y, 1));
    for x in from.0.x..=to.0.x {
        for y in from.0.y..=to.0.y {
            for z in from.0.z..=to.0.z {
                let side = BlockPos::new(x, y, z);
                if !visited.contains(&side) {
                    accept(visited, side);
                }
            }
        }
    }
}

/// Create's `SawBlock`.
pub struct SawBlock;

impl BlockMetadata for SawBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &["create:mechanical_saw"])
    }
}

impl BlockBehaviour for SawBlock {
    /// `DirectionalAxisKineticBlock.getStateForPlacement`, and `FLIPPED`
    /// by the way the player faces.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let sneaking = entity.is_sneaking();
        let towards = entity.get_horizontal_facing().to_block_direction();
        let mut facing = entity.get_entity_facing_order()[0]
            .to_block_direction()
            .opposite();
        if sneaking {
            facing = facing.opposite();
        }
        let along_first = if facing.is_horizontal() {
            let shaft_above = prefers_shaft(args.world, args.position, BlockDirection::Up);
            let shaft_below = prefers_shaft(args.world, args.position, BlockDirection::Down);
            if shaft_above || shaft_below {
                facing.to_axis() == Axis::X
            } else {
                facing.to_axis() == Axis::Z
            }
        } else {
            let mut preferred: Option<Axis> = None;
            for side in BlockDirection::all()
                .into_iter()
                .filter(BlockDirection::is_horizontal)
            {
                if !prefers_shaft(args.world, args.position, side) {
                    continue;
                }
                if preferred.is_some_and(|axis| axis != side.to_axis()) {
                    preferred = None;
                    break;
                }
                preferred = Some(side.to_axis());
            }
            preferred.map_or(towards.to_axis() == Axis::X, |axis| axis == Axis::X)
        };
        let flipped = facing.to_axis() == Axis::Y
            && matches!(towards, BlockDirection::South | BlockDirection::East);
        mods::state_with(
            args.block,
            &[
                ("facing", direction_name(facing)),
                (
                    "axis_along_first",
                    if along_first { "true" } else { "false" },
                ),
                ("flipped", if flipped { "true" } else { "false" }),
            ],
        )
        .map_or(args.block.default_state.id, |state| state.id)
    }

    /// `useItemOn`: nothing in the hand takes what an upright saw holds.
    fn placed(&self, args: PlacedArgs<'_>) {
        super::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !args.item_stack.is_empty() {
            return if wrench::is_wrench(args.item_stack) {
                wrench::use_on(&args)
            } else {
                BlockActionResult::PassToDefaultBlockAction
            };
        }
        if args.player.is_spectator()
            || facing(args.world.get_block_state_id(args.position)) != Some(BlockDirection::Up)
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(saw) = entity.as_any().downcast_ref::<BreakingBlockEntity>() else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(Tool::Saw(state)) = saw.tool() else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        state.take_stacks(args.player, args.world, saw);
        BlockActionResult::Success
    }

    /// `entityInside`: what stands in a turning saw is cut.
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        entity_inside(&args);
    }

    /// `updateEntityAfterFallOn`: an item that falls on a turning, upright
    /// saw is cut.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        let Some(item) = args.entity.get_item_entity() else {
            return;
        };
        let entity = args.entity.get_entity();
        let world = entity.world.load();
        let at = BlockPos::floored_v(entity.pos.load());
        let Some(block_entity) = world.get_block_entity(&at) else {
            return;
        };
        let Some(saw) = block_entity.as_any().downcast_ref::<BreakingBlockEntity>() else {
            return;
        };
        if let Some(Tool::Saw(state)) = saw.tool()
            && saw.speed() != 0.0
        {
            state.insert_item_entity(saw, &world, item);
        }
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// `DirectionalAxisKineticBlock.prefersConnectionTo` for a shaft.
fn prefers_shaft(world: &World, position: &BlockPos, direction: BlockDirection) -> bool {
    let side = position.offset(direction.to_offset());
    let (block, state) = world.get_block_and_state(&side);
    super::rotation::rotation(block, state.id)
        .is_some_and(|it| it.has_shaft_towards(state.id, direction.opposite()))
}
