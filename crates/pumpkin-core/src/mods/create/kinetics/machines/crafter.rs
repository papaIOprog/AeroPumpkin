//! Create's mechanical crafter (`create:mechanical_crafter`), ported from
//! Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.crafter`.

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::recipe::{DynamicRecipe, OwnedCraftingRecipe, OwnedRecipeIngredient};
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::super::belt;
use super::super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnPlaceArgs, PathComputationType, PlacedArgs,
    UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::set_props;
use crate::mods::create::logistics::inventory::{self, Handler, ItemHandler};
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;

pub const MECHANICAL_CRAFTER: &str = "create:mechanical_crafter";
const CRAFTER_SLOT_COVER: &str = "create:crafter_slot_cover";

/// `CStress.setImpact(2.0)` on `AllBlocks.MECHANICAL_CRAFTER`.
const STRESS_IMPACT: f32 = 2.0;
const LAZY_TICK_RATE: i32 = 20;
const EXPORT_COUNTDOWN: i32 = 1000;
const CRAFT_COUNTDOWN: i32 = 2000;

/// `net.createmod.catnip.math.Pointing`: the arrow on the crafter's front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointing {
    Up,
    Left,
    Down,
    Right,
}

impl Pointing {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Left => "left",
            Self::Down => "down",
            Self::Right => "right",
        }
    }

    fn from_state(state: BlockStateId) -> Self {
        match mods::state_prop(state, "pointing") {
            Some("left") => Self::Left,
            Some("down") => Self::Down,
            Some("right") => Self::Right,
            _ => Self::Up,
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Up => Self::Right,
            Self::Right => Self::Down,
            Self::Down => Self::Left,
            Self::Left => Self::Up,
        }
    }

    /// `MechanicalCrafterBlock.getTargetDirection`: world direction the arrow
    /// points when the crafter faces `block_facing`.
    #[must_use]
    pub const fn target_direction(self, block_facing: BlockDirection) -> BlockDirection {
        match self {
            Self::Up => BlockDirection::Up,
            Self::Down => BlockDirection::Down,
            Self::Right => block_facing.rotate_counter_clockwise(),
            Self::Left => block_facing.rotate_clockwise(),
        }
    }

    /// `MechanicalCrafterBlock.pointingFromFacing`: pointing for a crafter
    /// placed on `face` of an existing crafter facing `block_facing`.
    #[must_use]
    const fn from_clicked_face(face: BlockDirection, block_facing: BlockDirection) -> Self {
        let positive = matches!(block_facing, BlockDirection::East | BlockDirection::South);
        match face {
            BlockDirection::Down => Self::Up,
            BlockDirection::East | BlockDirection::North => {
                if positive {
                    Self::Left
                } else {
                    Self::Right
                }
            }
            BlockDirection::West | BlockDirection::South => {
                if positive {
                    Self::Right
                } else {
                    Self::Left
                }
            }
            BlockDirection::Up => Self::Down,
        }
    }

    /// `GroupedItems.mergeOnto` grid offset when merging into the target crafter.
    const fn merge_offset(self) -> (i32, i32) {
        match self {
            Self::Left => (1, 0),
            Self::Right => (-1, 0),
            Self::Down => (0, 1),
            Self::Up => (0, -1),
        }
    }
}

/// `MechanicalCrafterBlockEntity.Phase`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Accepting,
    Assembling,
    Exporting,
    Waiting,
    Crafting,
    Inserting,
}

impl Phase {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Accepting => "ACCEPTING",
            Self::Assembling => "ASSEMBLING",
            Self::Exporting => "EXPORTING",
            Self::Waiting => "WAITING",
            Self::Crafting => "CRAFTING",
            Self::Inserting => "INSERTING",
        }
    }

    fn from_str(name: &str) -> Self {
        match name {
            "ACCEPTING" => Self::Accepting,
            "ASSEMBLING" => Self::Assembling,
            "EXPORTING" => Self::Exporting,
            "WAITING" => Self::Waiting,
            "CRAFTING" => Self::Crafting,
            "INSERTING" => Self::Inserting,
            _ => Self::Idle,
        }
    }
}

/// `RecipeGridHandler.GroupedItems`.
#[derive(Clone, Default)]
struct GroupedItems {
    grid: HashMap<(i32, i32), ItemStack>,
}

impl GroupedItems {
    fn single(stack: ItemStack) -> Self {
        let mut grid = HashMap::new();
        grid.insert((0, 0), stack);
        Self { grid }
    }

    fn only_empty(&self) -> bool {
        self.grid.values().all(ItemStack::is_empty)
    }

    fn merge_onto(&self, other: &mut Self, pointing: Pointing) {
        let (dx, dy) = pointing.merge_offset();
        for (&(x, y), stack) in &self.grid {
            other.grid.insert((x + dx, y + dy), stack.clone());
        }
    }

    fn write(&self, nbt: &mut NbtCompound) {
        let entries: Vec<NbtTag> = self
            .grid
            .iter()
            .map(|(&(x, y), stack)| {
                let mut entry = NbtCompound::new();
                entry.put_int("x", x);
                entry.put_int("y", y);
                let mut item = NbtCompound::new();
                if !stack.is_empty() {
                    stack.write_item_stack(&mut item);
                }
                entry.put_compound("item", item);
                NbtTag::Compound(entry)
            })
            .collect();
        nbt.put_list("Grid", entries);
    }

    fn read(nbt: &NbtCompound) -> Self {
        let mut grid = HashMap::new();
        if let Some(list) = nbt.get_list("Grid") {
            for tag in list {
                let Some(entry) = tag.extract_compound() else {
                    continue;
                };
                let x = entry.get_int("x").unwrap_or(0);
                let y = entry.get_int("y").unwrap_or(0);
                let stack = entry
                    .get_compound("item")
                    .and_then(ItemStack::read_item_stack)
                    .unwrap_or_else(|| ItemStack::EMPTY.clone());
                grid.insert((x, y), stack);
            }
        }
        Self { grid }
    }

    /// `MechanicalCraftingInput.of`: tight bounding box of non-empty items in
    /// row-major order (top row = `max_y`, left column = `min_x`).
    fn to_crafting_grid(&self) -> Option<(usize, usize, Vec<ItemStack>)> {
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for (&(x, y), stack) in &self.grid {
            if stack.is_empty() {
                continue;
            }
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        if min_x > max_x || min_y > max_y {
            return None;
        }
        let width = usize::try_from(max_x - min_x + 1).ok()?;
        let height = usize::try_from(max_y - min_y + 1).ok()?;
        let mut items = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let key = (min_x + x as i32, max_y - y as i32);
                let stack = self
                    .grid
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| ItemStack::EMPTY.clone());
                items.push(stack);
            }
        }
        Some((width, height, items))
    }
}

/// `ConnectedInputHandler.ConnectedInput`.
#[derive(Clone)]
struct ConnectedInput {
    is_controller: bool,
    data: Vec<BlockPos>,
}

impl Default for ConnectedInput {
    fn default() -> Self {
        Self {
            is_controller: true,
            data: vec![BlockPos::ZERO],
        }
    }
}

impl ConnectedInput {
    fn attach_to(&mut self, controller: BlockPos, mine: BlockPos) {
        self.is_controller = false;
        self.data.clear();
        self.data.push(BlockPos::new(
            controller.0.x - mine.0.x,
            controller.0.y - mine.0.y,
            controller.0.z - mine.0.z,
        ));
    }

    fn controller_pos(&self, mine: BlockPos) -> BlockPos {
        let offset = self.data.first().copied().unwrap_or(BlockPos::ZERO);
        BlockPos::new(
            mine.0.x + offset.0.x,
            mine.0.y + offset.0.y,
            mine.0.z + offset.0.z,
        )
    }

    fn write(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Controller", self.is_controller);
        let list: Vec<NbtTag> = self
            .data
            .iter()
            .map(|pos| {
                let mut tag = NbtCompound::new();
                tag.put_int("X", pos.0.x);
                tag.put_int("Y", pos.0.y);
                tag.put_int("Z", pos.0.z);
                NbtTag::Compound(tag)
            })
            .collect();
        nbt.put_list("Data", list);
    }

    fn read(nbt: &NbtCompound) -> Self {
        let mut is_controller = nbt.get_bool("Controller").unwrap_or(true);
        let mut data = Vec::new();
        if let Some(list) = nbt.get_list("Data") {
            for tag in list {
                let Some(entry) = tag.extract_compound() else {
                    continue;
                };
                data.push(BlockPos::new(
                    entry.get_int("X").unwrap_or(0),
                    entry.get_int("Y").unwrap_or(0),
                    entry.get_int("Z").unwrap_or(0),
                ));
            }
        }
        if data.is_empty() {
            is_controller = true;
            data.push(BlockPos::ZERO);
        }
        Self {
            is_controller,
            data,
        }
    }
}

struct CrafterState {
    slot: ItemStack,
    grouped: GroupedItems,
    input: ConnectedInput,
    phase: Phase,
    countdown: i32,
    covered: bool,
    was_powered: bool,
    redraw: bool,
}

impl Default for CrafterState {
    fn default() -> Self {
        Self {
            slot: ItemStack::EMPTY.clone(),
            grouped: GroupedItems::default(),
            input: ConnectedInput::default(),
            phase: Phase::Idle,
            countdown: 0,
            covered: false,
            was_powered: true,
            redraw: false,
        }
    }
}

/// Create's `MechanicalCrafterBlockEntity`.
pub struct CrafterBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<CrafterState>,
    changed: AtomicBool,
    lazy_counter: AtomicI32,
}

impl CrafterBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            state: Mutex::new(CrafterState::default()),
            changed: AtomicBool::new(false),
            lazy_counter: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let crafter = Self::new(position);
        *crafter
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut state = crafter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(inv) = nbt.get_compound("Inventory")
            && let Some(stacks) = inventory::read_stacks(inv)
            && let Some(first) = stacks.into_iter().next()
        {
            state.slot = first;
        }
        if let Some(conn) = nbt.get_compound("ConnectedInput") {
            state.input = ConnectedInput::read(conn);
        }
        if let Some(grouped) = nbt.get_compound("GroupedItems") {
            state.grouped = GroupedItems::read(grouped);
        }
        state.phase = nbt.get_string("Phase").map_or(Phase::Idle, Phase::from_str);
        state.countdown = nbt.get_int("CountDown").unwrap_or(0);
        state.covered = nbt.get_bool("Cover").unwrap_or(false);
        drop(state);
        crafter
    }

    fn speed(&self) -> f32 {
        kinetics::cell_speed(&self.kinetic)
    }

    fn countdown_speed(&self) -> i32 {
        let speed = self.speed();
        if speed == 0.0 {
            0
        } else {
            (speed.abs() as i32).clamp(4, 250)
        }
    }

    fn facing(&self, world: &World) -> BlockDirection {
        facing(world.get_block_state_id(&self.position)).unwrap_or(BlockDirection::North)
    }

    fn pointing(&self, world: &World) -> Pointing {
        Pointing::from_state(world.get_block_state_id(&self.position))
    }

    fn target_direction(&self, world: &World) -> BlockDirection {
        self.pointing(world).target_direction(self.facing(world))
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// Inserts up to 1 item into this single crafter slot (not connected group).
    fn insert_single(&self, world: &Arc<World>, stack: &ItemStack, simulate: bool) -> ItemStack {
        if stack.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.phase != Phase::Idle || state.covered || !state.slot.is_empty() {
            return stack.clone();
        }
        let remainder = stack.copy_with_count(stack.item_count - 1);
        if !simulate {
            state.slot = stack.copy_with_count(1);
            drop(state);
            world.play_sound_fine(
                Sound::EntityItemFrameAddItem,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.25,
                0.5,
            );
            self.changed.store(true, Ordering::Relaxed);
            self.check_completed_recipe(world, false);
        }
        remainder
    }

    /// `getInvCapability`: combined handler across this crafter's `ConnectedInput`.
    #[must_use]
    pub fn item_handler(self: &Arc<Self>, world: &Arc<World>) -> Handler {
        let members = connected_members(world, self);
        Arc::new(ConnectedCrafterHandler {
            world: Arc::clone(world),
            members,
        })
    }

    fn crafting_item_present(&self) -> bool {
        !self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .slot
            .is_empty()
    }

    fn crafting_item_or_cover_present(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.slot.is_empty() || state.covered
    }

    /// `checkCompletedRecipe`.
    fn check_completed_recipe(&self, world: &Arc<World>, powered_start: bool) {
        if self.speed() == 0.0 {
            return;
        }
        let Some(root) = crafter_at(world, &self.position) else {
            return;
        };
        let Some(chain) = chain_crafters(world, &root, powered_start) else {
            return;
        };
        for crafter in &chain {
            crafter.begin(world);
        }
    }

    /// `begin`.
    fn begin(&self, world: &Arc<World>) {
        let start_assembling = preceding_crafters(world, self.position).is_empty();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let taken = std::mem::replace(&mut state.slot, ItemStack::EMPTY.clone());
        state.grouped = GroupedItems::single(taken);
        if start_assembling {
            state.phase = Phase::Assembling;
            state.countdown = 1;
        } else {
            state.phase = Phase::Accepting;
        }
        drop(state);
        self.sync(world);
    }

    /// `continueIfAllPrecedingFinished`.
    fn continue_if_all_preceding_finished(&self, world: &Arc<World>) {
        let preceding = preceding_crafters(world, self.position);
        for prev in &preceding {
            let waiting = prev
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .phase
                == Phase::Waiting;
            if !waiting {
                return;
            }
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.phase = Phase::Assembling;
        state.countdown = 1;
        drop(state);
        self.sync(world);
    }

    /// `tryInsert`: delivers crafted results to a belt/depot/inventory in
    /// `target_direction`, else ejects the whole grid.
    fn try_insert(&self, world: &Arc<World>) {
        let dir = self.target_direction(world);
        let target_pos = self.position.offset(dir.to_offset());
        let direct = belt::direct_input_at(world, &target_pos)
            .filter(|input| belt::can_insert_from_side(input, world, dir));
        let handler = if direct.is_none() {
            inventory::handler_at(world, &target_pos)
        } else {
            None
        };
        if direct.is_none() && handler.is_none() {
            self.eject_whole_grid(world);
            return;
        }
        let (was_inserting, entries) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.phase == Phase::Inserting,
                state
                    .grouped
                    .grid
                    .iter()
                    .map(|(k, v)| (*k, v.clone()))
                    .collect::<Vec<_>>(),
            )
        };
        let mut remaining = HashMap::new();
        let mut moved_any = false;
        for (key, stack) in entries {
            if stack.is_empty() {
                continue;
            }
            let rem = direct.as_ref().map_or_else(
                || {
                    handler.as_ref().map_or_else(
                        || stack.clone(),
                        |inv| inventory::insert_stacked(inv.as_ref(), &stack, false),
                    )
                },
                |input| belt::insert_from_side(input, world, &stack, dir),
            );
            if rem.item_count != stack.item_count {
                moved_any = true;
            }
            if !rem.is_empty() {
                remaining.insert(key, rem);
            }
        }
        let empty = remaining.is_empty();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.grouped.grid = remaining;
            if !empty {
                state.phase = Phase::Inserting;
            }
        }
        if empty {
            self.eject_whole_grid(world);
        } else if moved_any || !was_inserting {
            self.sync(world);
        }
    }

    /// `ejectWholeGrid`.
    fn eject_whole_grid(&self, world: &Arc<World>) {
        let Some(root) = crafter_at(world, &self.position) else {
            self.eject(world);
            return;
        };
        let chain = all_crafters_in_chain(world, &root);
        for crafter in chain {
            crafter.eject(world);
        }
    }

    /// `eject`: drops held slot & grouped items in front of the crafter and
    /// resets to `Idle`.
    fn eject(&self, world: &Arc<World>) {
        let dir = self.facing(world).to_offset();
        let eject_pos = self.position.to_centered_f64().add_raw(
            f64::from(dir.x) * 0.75,
            f64::from(dir.y) * 0.75,
            f64::from(dir.z) * 0.75,
        );
        let drops = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut items: Vec<ItemStack> = std::mem::take(&mut state.grouped.grid)
                .into_values()
                .filter(|stack| !stack.is_empty())
                .collect();
            let slot = std::mem::replace(&mut state.slot, ItemStack::EMPTY.clone());
            if !slot.is_empty() {
                items.push(slot);
            }
            state.phase = Phase::Idle;
            state.countdown = 0;
            items
        };
        for stack in drops {
            world.drop_stack_at(eject_pos, Vector3::default(), stack);
        }
        self.sync(world);
    }

    fn tick_phase(&self, world: &Arc<World>) {
        let phase = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .phase;
        if phase == Phase::Accepting {
            return;
        }
        let powered = block_receives_redstone_power(world, &self.position);
        let rising = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = state.was_powered;
            state.was_powered = powered;
            !prev && powered
        };
        if rising {
            self.check_completed_recipe(world, true);
        }

        let step = self.countdown_speed();
        match phase {
            Phase::Assembling => self.tick_assembling(world, step),
            Phase::Exporting => self.tick_exporting(world, step),
            Phase::Crafting => self.tick_crafting(world, step),
            Phase::Inserting => {
                let dir = self.target_direction(world);
                let target_pos = self.position.offset(dir.to_offset());
                if belt::direct_input_at(world, &target_pos)
                    .is_some_and(|input| belt::can_insert_from_side(&input, world, dir))
                {
                    self.try_insert(world);
                }
            }
            Phase::Idle | Phase::Accepting | Phase::Waiting => {}
        }
    }

    fn advance_countdown(&self, step: i32) -> (i32, bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = state.countdown;
        state.countdown -= step;
        if state.countdown < 0 {
            state.countdown = 0;
            (prev, true)
        } else {
            (prev, false)
        }
    }

    fn tick_assembling(&self, world: &Arc<World>, step: i32) {
        if !self.advance_countdown(step).1 {
            return;
        }
        if targeting_crafter(world, self.position).is_some() {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.phase = Phase::Exporting;
            state.countdown = if state.grouped.only_empty() {
                0
            } else {
                EXPORT_COUNTDOWN
            };
            drop(state);
            self.sync(world);
            return;
        }
        let grouped = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .grouped
            .clone();
        if let Some(result) = apply_crafter_recipe(world, &grouped) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.grouped = GroupedItems::single(result);
            state.phase = Phase::Crafting;
            state.countdown = CRAFT_COUNTDOWN;
            drop(state);
            self.sync(world);
        } else {
            self.eject_whole_grid(world);
        }
    }

    fn tick_exporting(&self, world: &Arc<World>, step: i32) {
        if !self.advance_countdown(step).1 {
            return;
        }
        let Some(target) = targeting_crafter(world, self.position) else {
            self.eject_whole_grid(world);
            return;
        };
        let pointing = self.pointing(world);
        let (grouped, empty) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let taken = std::mem::take(&mut state.grouped);
            let empty = taken.only_empty();
            state.phase = Phase::Waiting;
            state.countdown = 0;
            (taken, empty)
        };
        let grid_len = {
            let mut target_state = target
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            grouped.merge_onto(&mut target_state.grouped, pointing);
            target_state.grouped.grid.len()
        };
        if !empty {
            let pitch = grid_len as f32 / 16.0 + 0.5;
            play_crafter_click(world, self.position, pitch);
        }
        self.sync(world);
        target.continue_if_all_preceding_finished(world);
        target.sync(world);
    }

    fn tick_crafting(&self, world: &Arc<World>, step: i32) {
        let (prev, done) = self.advance_countdown(step);
        let now = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .countdown;
        if prev >= 1000 && now < 1000 {
            play_crafter_click(world, self.position, 2.0);
            world.play_sound_fine(
                Sound::EntityItemBreak,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.125,
                0.75,
            );
        }
        if done {
            self.try_insert(world);
        }
    }
}

fn play_crafter_click(world: &World, pos: BlockPos, pitch: f32) {
    let at = pos.to_centered_f64();
    world.play_sound_fine(
        Sound::BlockNetheriteBlockHit,
        SoundCategory::Blocks,
        &at,
        0.25,
        pitch,
    );
    world.play_sound_fine(
        Sound::BlockWoodenTrapdoorOpen,
        SoundCategory::Blocks,
        &at,
        0.125,
        pitch,
    );
}

/// Combined `ItemHandler` over a group of connected crafters (insert-only,
/// max stack 1 per slot).
struct ConnectedCrafterHandler {
    world: Arc<World>,
    members: Vec<Arc<CrafterBlockEntity>>,
}

impl ItemHandler for ConnectedCrafterHandler {
    fn slots(&self) -> usize {
        self.members.len()
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.members.get(slot).map_or_else(
            || ItemStack::EMPTY.clone(),
            |crafter| {
                crafter
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .slot
                    .clone()
            },
        )
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        self.members.get(slot).map_or_else(
            || stack.clone(),
            |crafter| crafter.insert_single(&self.world, stack, simulate),
        )
    }

    fn extract(&self, _slot: usize, _amount: u8, _simulate: bool) -> ItemStack {
        ItemStack::EMPTY.clone()
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        1
    }

    fn is_item_valid(&self, slot: usize, _stack: &ItemStack) -> bool {
        self.members.get(slot).is_some_and(|crafter| {
            let state = crafter
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.phase == Phase::Idle && !state.covered && state.slot.is_empty()
        })
    }
}

/// `ConnectedInput.getInventories`: resolves the controller and sorts all
/// connected crafters top-to-bottom, left-to-right as seen from their front.
fn connected_members(
    world: &World,
    crafter: &Arc<CrafterBlockEntity>,
) -> Vec<Arc<CrafterBlockEntity>> {
    let (is_controller, controller_pos) = {
        let state = crafter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            state.input.is_controller,
            state.input.controller_pos(crafter.position),
        )
    };
    let controller = if is_controller {
        Arc::clone(crafter)
    } else {
        let Some(found) = crafter_at(world, &controller_pos) else {
            return vec![Arc::clone(crafter)];
        };
        found
    };
    let face = controller.facing(world);
    let positive = matches!(face, BlockDirection::East | BlockDirection::South);
    let compare_axis = face.rotate_clockwise().to_axis();
    let modifier = if positive { 1 } else { -1 } * if compare_axis == Axis::Z { -1 } else { 1 };

    let mut offsets = controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .input
        .data
        .clone();
    offsets.sort_by(|a, b| {
        let by_y = b.0.y.cmp(&a.0.y);
        if by_y != std::cmp::Ordering::Equal {
            return by_y;
        }
        let (ca, cb) = match compare_axis {
            Axis::X => (a.0.x, b.0.x),
            Axis::Y => (a.0.y, b.0.y),
            Axis::Z => (a.0.z, b.0.z),
        };
        if modifier > 0 {
            ca.cmp(&cb)
        } else {
            cb.cmp(&ca)
        }
    });
    offsets
        .into_iter()
        .filter_map(|off| {
            let pos = BlockPos::new(
                controller.position.0.x + off.0.x,
                controller.position.0.y + off.0.y,
                controller.position.0.z + off.0.z,
            );
            crafter_at(world, &pos)
        })
        .collect()
}

/// `ConnectedInputHandler.toggleConnection`.
fn toggle_connection(world: &Arc<World>, pos1: BlockPos, pos2: BlockPos) {
    let (Some(c1), Some(c2)) = (crafter_at(world, &pos1), crafter_at(world, &pos2)) else {
        return;
    };
    let ctrl1 = c1
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .input
        .controller_pos(pos1);
    let ctrl2 = c2
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .input
        .controller_pos(pos2);
    if ctrl1 == ctrl2 {
        let Some(controller) = crafter_at(world, &ctrl1) else {
            return;
        };
        let mut positions: HashSet<BlockPos> = controller
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .input
            .data
            .iter()
            .map(|off| {
                BlockPos::new(
                    ctrl1.0.x + off.0.x,
                    ctrl1.0.y + off.0.y,
                    ctrl1.0.z + off.0.z,
                )
            })
            .collect();
        positions.remove(&pos1);
        positions.remove(&pos2);
        let mut frontier = VecDeque::from([pos2]);
        let mut split_group = Vec::new();
        while let Some(cur) = frontier.pop_front() {
            for side in BlockDirection::all() {
                let next = cur.offset(side.to_offset());
                if positions.remove(&next) {
                    split_group.push(next);
                    frontier.push_back(next);
                }
            }
        }
        init_connected_group(world, &c1, positions);
        init_connected_group(world, &c2, split_group);
        return;
    }
    let Some(root1) = crafter_at(world, &ctrl1) else {
        return;
    };
    let Some(root2) = crafter_at(world, &ctrl2) else {
        return;
    };
    let offsets2 = root2
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .input
        .data
        .clone();
    let mut added = Vec::new();
    for off in offsets2 {
        let member_pos = BlockPos::new(
            ctrl2.0.x + off.0.x,
            ctrl2.0.y + off.0.y,
            ctrl2.0.z + off.0.z,
        );
        if let Some(member) = crafter_at(world, &member_pos) {
            let mut ms = member
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ms.input.attach_to(ctrl1, member_pos);
            ms.redraw = true;
            drop(ms);
            member.sync(world);
        }
        added.push(BlockPos::new(
            member_pos.0.x - ctrl1.0.x,
            member_pos.0.y - ctrl1.0.y,
            member_pos.0.z - ctrl1.0.z,
        ));
    }
    let mut rs = root1
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rs.input.data.extend(added);
    rs.redraw = true;
    drop(rs);
    root1.sync(world);
}

fn init_connected_group(
    world: &Arc<World>,
    controller: &Arc<CrafterBlockEntity>,
    members: impl IntoIterator<Item = BlockPos>,
) {
    let mut input = ConnectedInput::default();
    let root_pos = controller.position;
    for pos in members {
        if let Some(member) = crafter_at(world, &pos) {
            let mut ms = member
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ms.input.attach_to(root_pos, pos);
            ms.redraw = true;
            drop(ms);
            member.sync(world);
            input.data.push(BlockPos::new(
                pos.0.x - root_pos.0.x,
                pos.0.y - root_pos.0.y,
                pos.0.z - root_pos.0.z,
            ));
        }
    }
    let mut rs = controller
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rs.input = input;
    rs.redraw = true;
    drop(rs);
    controller.sync(world);
}

/// `RecipeGridHandler.getTargetingCrafter`.
fn targeting_crafter(world: &World, pos: BlockPos) -> Option<Arc<CrafterBlockEntity>> {
    let state = world.get_block_state_id(&pos);
    let block_facing = facing(state)?;
    let target_pos = pos.offset(
        Pointing::from_state(state)
            .target_direction(block_facing)
            .to_offset(),
    );
    let target_state = world.get_block_state_id(&target_pos);
    if Block::from_state_id(target_state).name != MECHANICAL_CRAFTER
        || facing(target_state) != Some(block_facing)
    {
        return None;
    }
    crafter_at(world, &target_pos)
}

/// `RecipeGridHandler.getPrecedingCrafters`.
fn preceding_crafters(world: &World, pos: BlockPos) -> Vec<Arc<CrafterBlockEntity>> {
    let state = world.get_block_state_id(&pos);
    let Some(block_facing) = facing(state) else {
        return Vec::new();
    };
    let my_target = Pointing::from_state(state).target_direction(block_facing);
    let mut result = Vec::new();
    for side in BlockDirection::all() {
        if side.to_axis() == block_facing.to_axis() || side == my_target {
            continue;
        }
        let neighbour_pos = pos.offset(side.to_offset());
        let neighbour_state = world.get_block_state_id(&neighbour_pos);
        if Block::from_state_id(neighbour_state).name != MECHANICAL_CRAFTER
            || facing(neighbour_state) != Some(block_facing)
        {
            continue;
        }
        let neighbour_target = Pointing::from_state(neighbour_state).target_direction(block_facing);
        if neighbour_target == side.opposite()
            && let Some(be) = crafter_at(world, &neighbour_pos)
        {
            result.push(be);
        }
    }
    result
}

/// `RecipeGridHandler.getAllCraftersOfChainIf`: traverses the connected arrow
/// DAG from `root`; returns `None` if there is a cycle, everything is empty,
/// or (unless `powered_start`) any slot in the chain is neither filled nor covered.
fn chain_crafters(
    world: &World,
    root: &Arc<CrafterBlockEntity>,
    powered_start: bool,
) -> Option<Vec<Arc<CrafterBlockEntity>>> {
    let mut crafters = Vec::new();
    let mut frontier: VecDeque<(Arc<CrafterBlockEntity>, Option<BlockPos>)> = VecDeque::new();
    let mut visited = HashSet::new();
    frontier.push_back((Arc::clone(root), None));
    let mut any_empty = false;
    let mut all_empty = true;

    while let Some((current, last)) = frontier.pop_front() {
        if !visited.insert(current.position) {
            return None;
        }
        let filled = if powered_start {
            current.crafting_item_present()
        } else {
            current.crafting_item_or_cover_present()
        };
        if filled {
            all_empty = false;
        } else {
            any_empty = true;
        }
        let cur_pos = current.position;
        if let Some(target) = targeting_crafter(world, cur_pos)
            && Some(target.position) != last
        {
            frontier.push_back((target, Some(cur_pos)));
        }
        for prev in preceding_crafters(world, cur_pos) {
            if Some(prev.position) != last {
                frontier.push_back((prev, Some(cur_pos)));
            }
        }
        crafters.push(current);
    }

    if (any_empty && !powered_start) || all_empty {
        None
    } else {
        Some(crafters)
    }
}

/// `RecipeGridHandler.getAllCraftersOfChain`: all crafters reachable via arrows
/// (for ejecting on break or click).
fn all_crafters_in_chain(
    world: &World,
    root: &Arc<CrafterBlockEntity>,
) -> Vec<Arc<CrafterBlockEntity>> {
    let mut crafters = Vec::new();
    let mut frontier: VecDeque<Arc<CrafterBlockEntity>> = VecDeque::new();
    let mut visited = HashSet::new();
    frontier.push_back(Arc::clone(root));
    while let Some(current) = frontier.pop_front() {
        if !visited.insert(current.position) {
            continue;
        }
        let cur_pos = current.position;
        if let Some(target) = targeting_crafter(world, cur_pos) {
            frontier.push_back(target);
        }
        for prev in preceding_crafters(world, cur_pos) {
            frontier.push_back(prev);
        }
        crafters.push(current);
    }
    crafters
}

/// `RecipeGridHandler.tryToApplyRecipe`: tries regular crafting recipes first
/// (shaped and shapeless), then Create's `create:mechanical_crafting` recipes.
fn apply_crafter_recipe(world: &World, grouped: &GroupedItems) -> Option<ItemStack> {
    let (width, height, grid) = grouped.to_crafting_grid()?;
    if let Some(server) = world.server.upgrade() {
        let regular = server.recipe_manager.with_recipes(|recipes| {
            recipes.iter().find_map(|recipe| {
                let DynamicRecipe::Crafting(crafting) = recipe else {
                    return None;
                };
                if recipe
                    .recipe_id()
                    .is_some_and(|id| id.ends_with("_manual_only"))
                {
                    return None;
                }
                match_regular_crafting(crafting, width, height, &grid)
            })
        });
        if regular.is_some() {
            return regular;
        }
    }
    for recipe in pumpkin_data::mods::mechanical_crafting_recipes() {
        if matches_mechanical(recipe, width, height, &grid) {
            return Some(recipe.result.clone());
        }
    }
    None
}

fn match_regular_crafting(
    recipe: &OwnedCraftingRecipe,
    width: usize,
    height: usize,
    grid: &[ItemStack],
) -> Option<ItemStack> {
    match recipe {
        OwnedCraftingRecipe::Shaped {
            key,
            pattern,
            result,
            ..
        } => {
            let (rw, rh, slots) = trimmed_shaped_pattern(key, pattern)?;
            if rw != width || rh != height {
                return None;
            }
            let normal = matches_shaped_orientation(width, height, grid, &slots, false);
            let mirrored = matches_shaped_orientation(width, height, grid, &slots, true);
            if !normal && !mirrored {
                return None;
            }
            let item = Item::from_registry_key(&result.item_id)?;
            Some(ItemStack::new(result.count, item))
        }
        OwnedCraftingRecipe::Shapeless {
            ingredients,
            result,
            ..
        } => {
            let non_empty: Vec<&Item> = grid
                .iter()
                .filter(|stack| !stack.is_empty())
                .map(|stack| stack.item)
                .collect();
            if non_empty.len() != ingredients.len()
                || !match_shapeless(ingredients, &non_empty, &mut vec![false; non_empty.len()])
            {
                return None;
            }
            let item = Item::from_registry_key(&result.item_id)?;
            Some(ItemStack::new(result.count, item))
        }
    }
}

fn trimmed_shaped_pattern(
    key: &[(char, OwnedRecipeIngredient)],
    pattern: &[String],
) -> Option<(usize, usize, Vec<Option<OwnedRecipeIngredient>>)> {
    let rows: Vec<Vec<Option<OwnedRecipeIngredient>>> = pattern
        .iter()
        .map(|row| {
            row.chars()
                .map(|ch| key.iter().find(|(k, _)| *k == ch).map(|(_, v)| v.clone()))
                .collect()
        })
        .collect();
    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut min_r = usize::MAX;
    let mut max_r = 0;
    let mut min_c = usize::MAX;
    let mut max_c = 0;
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell.is_some() {
                min_r = min_r.min(r);
                max_r = max_r.max(r);
                min_c = min_c.min(c);
                max_c = max_c.max(c);
            }
        }
    }
    if min_r > max_r || min_c > max_c || max_cols == 0 {
        return None;
    }
    let width = max_c - min_c + 1;
    let height = max_r - min_r + 1;
    let mut slots = Vec::with_capacity(width * height);
    for row in &rows[min_r..=max_r] {
        for c in min_c..=max_c {
            slots.push(row.get(c).cloned().flatten());
        }
    }
    Some((width, height, slots))
}

fn matches_shaped_orientation(
    width: usize,
    height: usize,
    grid: &[ItemStack],
    slots: &[Option<OwnedRecipeIngredient>],
    mirrored: bool,
) -> bool {
    for y in 0..height {
        for x in 0..width {
            let rx = if mirrored { width - 1 - x } else { x };
            let stack = &grid[y * width + x];
            match &slots[y * width + rx] {
                Some(ing) => {
                    if stack.is_empty() || !ing.match_item(stack.item) {
                        return false;
                    }
                }
                None => {
                    if !stack.is_empty() {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn match_shapeless(
    ingredients: &[OwnedRecipeIngredient],
    items: &[&Item],
    used: &mut [bool],
) -> bool {
    let Some((first, rest)) = ingredients.split_first() else {
        return true;
    };
    for (idx, item) in items.iter().enumerate() {
        if !used[idx] && first.match_item(item) {
            used[idx] = true;
            if match_shapeless(rest, items, used) {
                return true;
            }
            used[idx] = false;
        }
    }
    false
}

fn matches_mechanical(
    recipe: &pumpkin_data::mods::MechanicalCraftingRecipe,
    width: usize,
    height: usize,
    grid: &[ItemStack],
) -> bool {
    if recipe.width != width || recipe.height != height {
        return false;
    }
    let check = |mirrored: bool| {
        for y in 0..height {
            for x in 0..width {
                let rx = if mirrored { width - 1 - x } else { x };
                let stack = &grid[y * width + x];
                let slot = &recipe.ingredients[y * width + rx];
                if slot.is_empty() {
                    if !stack.is_empty() {
                        return false;
                    }
                } else if stack.is_empty() || !slot.contains(&stack.item) {
                    return false;
                }
            }
        }
        true
    };
    check(false) || (recipe.accept_mirrored && check(true))
}

impl KineticEntity for CrafterBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for CrafterBlockEntity {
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
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
        let lazy = self.lazy_counter.fetch_add(1, Ordering::Relaxed) + 1 >= LAZY_TICK_RATE;
        if lazy {
            self.lazy_counter.store(0, Ordering::Relaxed);
            let phase = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .phase;
            if phase == Phase::Idle && self.crafting_item_present() {
                self.check_completed_recipe(world, false);
            } else if phase == Phase::Inserting {
                self.try_insert(world);
            }
        }
        self.tick_phase(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut inv = NbtCompound::new();
        inventory::write_stacks(std::slice::from_ref(&state.slot), &mut inv);
        nbt.put_compound("Inventory", inv);
        let mut conn = NbtCompound::new();
        state.input.write(&mut conn);
        nbt.put_compound("ConnectedInput", conn);
        let mut grouped = NbtCompound::new();
        state.grouped.write(&mut grouped);
        nbt.put_compound("GroupedItems", grouped);
        nbt.put_string("Phase", state.phase.as_str().to_owned());
        nbt.put_int("CountDown", state.countdown);
        nbt.put_bool("Cover", state.covered);
        if state.redraw {
            nbt.put_bool("Redraw", true);
            state.redraw = false;
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        MECHANICAL_CRAFTER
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
        let entity: Arc<dyn BlockEntity> = Arc::clone(&self) as Arc<dyn BlockEntity>;
        kinetics::removed(world, &entity);
        let covered = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .covered;
        if covered && let Some(cover) = Item::from_registry_key(CRAFTER_SLOT_COVER) {
            world.drop_stack_at(
                position.to_centered_f64(),
                Vector3::default(),
                ItemStack::new(1, cover),
            );
        }
        self.eject_whole_grid(world);
        // Disconnect from any coplanar neighbours sharing our connected input.
        let my_ctrl = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .input
            .controller_pos(*position);
        for side in BlockDirection::all() {
            let other_pos = position.offset(side.to_offset());
            if let Some(other) = crafter_at(world, &other_pos) {
                let other_ctrl = other
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .input
                    .controller_pos(other_pos);
                if other_ctrl == my_ctrl {
                    toggle_connection(world, *position, other_pos);
                }
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The mechanical crafter block entity at `position`.
#[must_use]
pub fn crafter_at(world: &World, position: &BlockPos) -> Option<Arc<CrafterBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `EdgeInteractionHandler.getActivatedDirection` for a wrench click on a
/// non-front face of a crafter.
fn edge_connection_direction(
    world: &World,
    pos: BlockPos,
    block_facing: BlockDirection,
    clicked_face: BlockDirection,
    cursor: &Vector3<f32>,
) -> Option<BlockDirection> {
    if clicked_face == block_facing {
        return None;
    }
    let margin = 3.0 / 16.0;
    for dir in BlockDirection::all() {
        if dir.to_axis() == clicked_face.to_axis() || dir.to_axis() == block_facing.to_axis() {
            continue;
        }
        let near_edge = match dir {
            BlockDirection::East => f64::from(cursor.x) >= 1.0 - margin,
            BlockDirection::West => f64::from(cursor.x) <= margin,
            BlockDirection::Up => f64::from(cursor.y) >= 1.0 - margin,
            BlockDirection::Down => f64::from(cursor.y) <= margin,
            BlockDirection::South => f64::from(cursor.z) >= 1.0 - margin,
            BlockDirection::North => f64::from(cursor.z) <= margin,
        };
        if !near_edge {
            continue;
        }
        let neighbour = pos.offset(dir.to_offset());
        let state = world.get_block_state_id(&neighbour);
        if Block::from_state_id(state).name == MECHANICAL_CRAFTER
            && facing(state) == Some(block_facing)
        {
            return Some(dir);
        }
    }
    None
}

/// Create's `MechanicalCrafterBlock`.
pub struct MechanicalCrafterBlock;

impl BlockMetadata for MechanicalCrafterBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[MECHANICAL_CRAFTER])
    }
}

impl BlockBehaviour for MechanicalCrafterBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked_face = args.direction.opposite();
        let placed_on = args.position.offset(clicked_face.opposite().to_offset());
        let on_state = args.world.get_block_state_id(&placed_on);
        if Block::from_state_id(on_state).name == MECHANICAL_CRAFTER
            && !args.player.get_entity().is_sneaking()
            && let Some(other_facing) = facing(on_state)
        {
            let pointing = Pointing::from_clicked_face(clicked_face, other_facing);
            return set_props(
                args.block,
                args.block.default_state.id,
                &[
                    ("facing", direction_name(other_facing)),
                    ("pointing", pointing.as_str()),
                ],
            );
        }
        let dir = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
            .opposite();
        let pointing = if dir == clicked_face {
            Pointing::Up
        } else {
            Pointing::from_clicked_face(clicked_face, dir)
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(dir)),
                ("pointing", pointing.as_str()),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        crafter_front_interact(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            Hand::Right,
            &mut ItemStack::EMPTY.clone(),
        )
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if is_item(args.item_stack, "create:mechanical_arm") {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let state = args.world.get_block_state_id(args.position);
        let Some(block_facing) = facing(state) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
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
            if *args.hit.face == block_facing {
                let next = set_props(
                    args.block,
                    state,
                    &[("pointing", Pointing::from_state(state).next().as_str())],
                );
                return wrench::apply(args.world, args.block, args.position, state, next);
            }
            if let Some(edge_dir) = edge_connection_direction(
                args.world,
                *args.position,
                block_facing,
                *args.hit.face,
                args.hit.cursor_pos,
            ) {
                toggle_connection(
                    args.world,
                    *args.position,
                    args.position.offset(edge_dir.to_offset()),
                );
                args.world.play_sound_fine(
                    Sound::EntityItemFrameAddItem,
                    SoundCategory::Blocks,
                    &args.position.to_centered_f64(),
                    0.25,
                    0.1,
                );
                return BlockActionResult::SuccessServer;
            }
            return BlockActionResult::Pass;
        }
        let hand = if matches!(args.equipment_slot, EquipmentSlot::OffHand(_)) {
            Hand::Left
        } else {
            Hand::Right
        };
        crafter_front_interact(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            hand,
            args.item_stack,
        )
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

fn crafter_front_interact(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    face: BlockDirection,
    hand: Hand,
    stack: &mut ItemStack,
) -> BlockActionResult {
    let Some(crafter) = crafter_at(world, position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if face != crafter.facing(world) {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let (phase, covered, in_slot) = {
        let state = crafter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.phase, state.covered, state.slot.clone())
    };
    if phase != Phase::Idle {
        crafter.eject_whole_grid(world);
        return BlockActionResult::Success;
    }
    if !stack.is_empty() {
        if is_item(stack, CRAFTER_SLOT_COVER) {
            if covered || !in_slot.is_empty() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            crafter
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .covered = true;
            if !player.is_creative() {
                stack.decrement(1);
            }
            crafter.sync(world);
            crafter.check_completed_recipe(world, false);
            return BlockActionResult::SuccessServer;
        }
        let handler = crafter.item_handler(world);
        let remainder = inventory::insert_stacked(handler.as_ref(), stack, false);
        if remainder.item_count != stack.item_count {
            let inventory = player.inventory();
            let slot_index = match hand {
                Hand::Right => inventory.get_selected_slot() as usize,
                Hand::Left => PlayerInventory::OFF_HAND_SLOT,
            };
            player.sync_hand_slot(slot_index, remainder.clone());
            inventory.set_stack_in_hand(hand, remainder.clone());
            *stack = remainder;
            return BlockActionResult::Success;
        }
    }
    if in_slot.is_empty() {
        if covered {
            crafter
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .covered = false;
            if !player.is_creative()
                && let Some(cover) = Item::from_registry_key(CRAFTER_SLOT_COVER)
            {
                offer_or_drop_stack(player.as_ref(), ItemStack::new(1, cover));
            }
            crafter.sync(world);
            return BlockActionResult::Success;
        }
        return BlockActionResult::PassToDefaultBlockAction;
    }
    if !stack.is_empty() && !stack.are_items_and_components_equal(&in_slot) {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let taken = std::mem::replace(
        &mut crafter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .slot,
        ItemStack::EMPTY.clone(),
    );
    offer_or_drop_stack(player.as_ref(), taken);
    crafter.sync(world);
    BlockActionResult::Success
}

#[cfg(test)]
mod tests {
    use super::{GroupedItems, Pointing};
    use pumpkin_data::BlockDirection;
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;

    #[test]
    fn pointing_target_and_merge_follow_crafter_facing() {
        assert_eq!(
            Pointing::Right.target_direction(BlockDirection::South),
            BlockDirection::East
        );
        assert_eq!(
            Pointing::Left.target_direction(BlockDirection::South),
            BlockDirection::West
        );
        assert_eq!(
            Pointing::from_clicked_face(BlockDirection::East, BlockDirection::South),
            Pointing::Left
        );

        let mut right = GroupedItems::single(ItemStack::new(1, &Item::STICK));
        let left = GroupedItems::single(ItemStack::new(1, &Item::COAL));
        left.merge_onto(&mut right, Pointing::Right);
        let (w, h, grid) = right.to_crafting_grid().unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(grid[0].item.id, Item::COAL.id);
        assert_eq!(grid[1].item.id, Item::STICK.id);
    }
}
