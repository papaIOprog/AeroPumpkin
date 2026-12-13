//! Create's deployer (`create:deployer`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.deployer`. Belt/depot
//! recipes (`create:deploying`, `create:item_application`,
//! `create:sandpaper_polishing`), world item-application, block placement,
//! punch breaking/attacking, fist bumps, filter slot and `DeployerItemHandler`
//! are ported; arbitrary item/entity right-click interactions that require a
//! fake `ServerPlayer` are not yet ported.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component_impl::{EquipmentSlot, ToolImpl};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::ProcessingRecipe;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::Taggable;
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, FacingExt};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::Hand;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::super::belt::{self, TransportedItemStack};
use super::super::processing::apply_recipe_on;
use super::super::{
    self as kinetics, BeltProcessor, KineticCell, KineticData, KineticEntity, Processing,
    TransportedResult,
};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnShortInteractArgs, PathComputationType, PlacedArgs, PlayerPlacedArgs, SetValueSettingsArgs,
    UseWithItemArgs, block_drops,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, is_replaceable, set_props};
use crate::mods::create::logistics::depot;
use crate::mods::create::logistics::filter::FilteringBehaviour;
use crate::mods::create::logistics::inventory::{self, ItemHandler, can_stack};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;
use crate::world::loot::LootContextParameters;

pub const DEPLOYER: &str = "create:deployer";

/// `CStress.setImpact(4.0)` on `AllBlocks.DEPLOYER`.
const STRESS_IMPACT: f32 = 4.0;
const TIMER_EXTEND: i32 = 1000;
const TIMER_RETRACT: i32 = 500;
const SANDING_SHORT: &str = "create:sanding_short";

/// `DeployerBlockEntity.State`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Waiting,
    Expanding,
    Retracting,
    Dumping,
}

impl State {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "WAITING",
            Self::Expanding => "EXPANDING",
            Self::Retracting => "RETRACTING",
            Self::Dumping => "DUMPING",
        }
    }

    fn from_str(name: &str) -> Self {
        match name {
            "EXPANDING" => Self::Expanding,
            "RETRACTING" => Self::Retracting,
            "DUMPING" => Self::Dumping,
            _ => Self::Waiting,
        }
    }
}

/// `DeployerBlockEntity.Mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    Punch,
    #[default]
    Use,
}

impl Mode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Punch => "PUNCH",
            Self::Use => "USE",
        }
    }

    fn from_str(name: &str) -> Self {
        if name == "PUNCH" {
            Self::Punch
        } else {
            Self::Use
        }
    }
}

struct DeployerState {
    state: State,
    mode: Mode,
    held_item: ItemStack,
    overflow: Vec<ItemStack>,
    timer: i32,
    reach: f32,
    fist_bump: bool,
    redstone_locked: bool,
    owner: Option<Uuid>,
    particle: Option<ItemStack>,
    break_target: Option<BlockPos>,
    break_progress: f32,
}

impl Default for DeployerState {
    fn default() -> Self {
        Self {
            state: State::Waiting,
            mode: Mode::Use,
            held_item: ItemStack::EMPTY.clone(),
            overflow: Vec::new(),
            timer: 0,
            reach: 1.0,
            fist_bump: false,
            redstone_locked: false,
            owner: None,
            particle: None,
            break_target: None,
            break_progress: 0.0,
        }
    }
}

/// Create's `DeployerBlockEntity`.
pub struct DeployerBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<DeployerState>,
    filtering: FilteringBehaviour,
    changed: AtomicBool,
}

impl DeployerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            state: Mutex::new(DeployerState::default()),
            filtering: FilteringBehaviour::new(),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let deployer = Self::new(position);
        *deployer
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut state = deployer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.state = nbt
            .get_string("State")
            .map_or(State::Waiting, State::from_str);
        state.mode = nbt.get_string("Mode").map_or(Mode::Use, Mode::from_str);
        state.timer = nbt.get_int("Timer").unwrap_or(0);
        state.redstone_locked = nbt.get_bool("Powered").unwrap_or(false);
        state.owner = nbt.get_uuid("Owner");
        state.held_item = nbt
            .get_compound("HeldItem")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        if let Some(list) = nbt.get_list("Overflow") {
            state.overflow = list
                .iter()
                .filter_map(|tag| tag.extract_compound().and_then(ItemStack::read_item_stack))
                .filter(|stack| !stack.is_empty())
                .collect();
        }
        state.fist_bump = nbt.get_bool("Fistbump").unwrap_or(false);
        state.reach = nbt.get_float("Reach").unwrap_or(1.0);
        drop(state);
        deployer.filtering.read_nbt(nbt);
        deployer
    }

    fn speed(&self) -> f32 {
        kinetics::cell_speed(&self.kinetic)
    }

    fn timer_speed(&self) -> i32 {
        let speed = self.speed();
        if speed == 0.0 {
            0
        } else {
            ((speed.abs() * 2.0) as i32).clamp(8, 512)
        }
    }

    fn facing(&self, world: &World) -> BlockDirection {
        facing(world.get_block_state_id(&self.position)).unwrap_or(BlockDirection::North)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `DeployerBlockEntity.changeMode`.
    fn change_mode(&self, world: &Arc<World>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.mode = match state.mode {
            Mode::Punch => Mode::Use,
            Mode::Use => Mode::Punch,
        };
        drop(state);
        self.sync(world);
    }

    /// `DeployerBlockEntity.redstoneUpdate`.
    fn redstone_update(&self, world: &Arc<World>) {
        let powered = block_receives_redstone_power(world, &self.position);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.redstone_locked == powered {
            return;
        }
        state.redstone_locked = powered;
        drop(state);
        self.sync(world);
    }

    /// `DeployerBlockEntity.start`: begins extending toward the block 2 ahead.
    fn start(&self, world: &World) {
        let dir = self.facing(world).to_offset();
        let center = self.position.to_centered_f64();
        let origin = center.add_raw(
            f64::from(dir.x) * 1.5,
            f64::from(dir.y) * 1.5,
            f64::from(dir.z) * 1.5,
        );
        let target = center.add_raw(
            f64::from(dir.x) * 2.5,
            f64::from(dir.y) * 2.5,
            f64::from(dir.z) * 2.5,
        );
        let dist = world
            .ray_trace_block(origin, target, false)
            .map_or(0.75, |(_, _, hit)| hit.sub(&origin).length().min(0.75));
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.state = State::Expanding;
        state.reach = 0.5 + dist as f32;
        state.timer = TIMER_EXTEND;
        drop(state);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `DeployerBlockEntity.getRecipe`: sandpaper polishing, deploying, or
    /// item application for `(input, held_item)`.
    fn recipe_for(input: &ItemStack, held: &ItemStack) -> Option<&'static ProcessingRecipe> {
        if input.is_empty() || held.is_empty() {
            return None;
        }
        if is_sandpaper(held)
            && let Some(recipe) =
                pumpkin_data::mods::processing_recipe("create:sandpaper_polishing", input.item)
        {
            return Some(recipe);
        }
        for kind in ["create:deploying", "create:item_application"] {
            for recipe in pumpkin_data::mods::all_processing_recipes() {
                if recipe.kind != kind || recipe.ingredients.len() < 2 {
                    continue;
                }
                if recipe.ingredients[0].contains(&input.item)
                    && recipe.ingredients[1].contains(&held.item)
                {
                    return Some(recipe);
                }
            }
        }
        None
    }

    /// `startFistBump`: two opposing `Mode::Punch` deployers 2..5 blocks apart.
    fn try_start_fist_bump(&self, world: &Arc<World>, facing_dir: BlockDirection) -> bool {
        let mut found = None;
        for dist in 2..5 {
            let other_pos = self.position.offset(facing_dir.to_offset() * dist);
            if !world.level.is_chunk_loaded(&other_pos.chunk_position()) {
                return false;
            }
            if let Some(other) = deployer_at(world, &other_pos) {
                found = Some((dist, other));
                break;
            }
        }
        let Some((dist, partner)) = found else {
            return false;
        };
        if partner.facing(world).opposite() != facing_dir || partner.speed() == 0.0 {
            return false;
        }
        let partner_punch = partner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mode
            == Mode::Punch;
        if !partner_punch {
            return false;
        }
        let reach = (dist - 2) as f32 * 0.5;
        for target in [self, partner.as_ref()] {
            let mut state = target
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.fist_bump = true;
            state.reach = reach;
            state.timer = TIMER_EXTEND;
            state.state = State::Expanding;
            drop(state);
            target.sync(world);
        }
        true
    }

    /// `triggerFistBump`.
    fn trigger_fist_bump(&self, world: &Arc<World>, facing_dir: BlockDirection) {
        let mut partner = None;
        for dist in 2..5 {
            let pos = self.position.offset(facing_dir.to_offset() * dist);
            if !world.level.is_chunk_loaded(&pos.chunk_position()) {
                return;
            }
            if let Some(other) = deployer_at(world, &pos) {
                partner = Some(other);
                break;
            }
        }
        let Some(partner) = partner else {
            return;
        };
        let ready = {
            let ps = partner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ps.fist_bump && ps.state == State::Expanding && ps.timer <= 0
        };
        if !ready {
            return;
        }
        for target in [self, partner.as_ref()] {
            let mut state = target
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.fist_bump = false;
            state.state = State::Retracting;
            state.timer = TIMER_EXTEND;
            drop(state);
            target.sync(world);
        }
        let mid = self
            .position
            .to_centered_f64()
            .add(&partner.position.to_centered_f64())
            .multiply(0.5, 0.5, 0.5);
        world.play_sound_fine(
            Sound::EntityPlayerAttackNodamage,
            SoundCategory::Blocks,
            &mid,
            0.75,
            0.75,
        );
    }

    /// `DeployerHandler.shouldActivate`.
    fn should_activate_world(&self, world: &World, facing_dir: BlockDirection) -> bool {
        let target_pos = self.position.offset(facing_dir.to_offset() * 2);
        let held = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held_item
            .clone();
        if !held.is_empty()
            && let Some(placed_block) = Block::from_item_id(held.item.id)
            && world.get_block(&target_pos) == placed_block
        {
            return false;
        }
        if !held.is_empty()
            && facing_dir == BlockDirection::Down
            && (belt::belt_at(world, &target_pos).is_some()
                || depot::depot_at(world, &target_pos).is_some())
        {
            return false;
        }
        true
    }

    /// `DeployerBlockEntity.activate` + `DeployerHandler.activateInner`.
    fn activate_world(&self, world: &Arc<World>, facing_dir: BlockDirection) {
        let clicked_pos = self.position.offset(facing_dir.to_offset() * 2);
        if facing_dir == BlockDirection::Down
            && (belt::belt_at(world, &clicked_pos).is_some()
                || depot::depot_at(world, &clicked_pos).is_some())
        {
            return;
        }
        let (mode, held) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.mode, state.held_item.clone())
        };
        match mode {
            Mode::Punch => self.activate_punch(world, clicked_pos, held),
            Mode::Use => self.activate_use(world, clicked_pos, held),
        }
    }

    fn activate_punch(&self, world: &Arc<World>, clicked_pos: BlockPos, mut held: ItemStack) {
        let low = clicked_pos.0.to_f64();
        let entities =
            world.get_entities_at_box(&BoundingBox::new(low, low.add_raw(1.0, 1.0, 1.0)));
        if let Some(target) = entities
            .iter()
            .find(|entity| entity.get_living_entity().is_some())
        {
            target.damage(target.as_ref(), 2.0, DamageType::GENERIC);
            if held.is_damageable() {
                let _ = held.damage_item(1);
                self.set_held_item(held);
            }
            return;
        }
        let (block, block_state) = world.get_block_and_state(&clicked_pos);
        if block_state.get_block_outline_shapes().next().is_none() || block_state.hardness < 0.0 {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.break_target = None;
            state.break_progress = 0.0;
            return;
        }
        if held.is_empty() {
            return;
        }
        let speed = tool_speed(&held, block);
        let step = if block_state.hardness <= 0.0 {
            1.0
        } else {
            (speed / block_state.hardness / 30.0) * 16.0
        };
        let done = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.break_target != Some(clicked_pos) {
                state.break_target = Some(clicked_pos);
                state.break_progress = 0.0;
            }
            state.break_progress += step;
            if state.break_progress >= 1.0 {
                state.break_target = None;
                state.break_progress = 0.0;
                true
            } else {
                false
            }
        };
        if !done {
            return;
        }
        let drops = block_drops(
            world,
            block,
            &LootContextParameters {
                tool: Some(held.clone()),
                block_state: Some(block_state),
                position: Some(clicked_pos.to_centered_f64()),
                ..Default::default()
            },
        );
        if world
            .break_block(
                &clicked_pos,
                None,
                BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
            )
            .is_some()
        {
            if held.is_damageable() {
                let _ = held.damage_item(1);
            }
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.held_item = held;
            for drop in drops {
                if !drop.is_empty() {
                    state.overflow.push(drop);
                }
            }
            drop(state);
            self.changed.store(true, Ordering::Relaxed);
        }
    }

    fn activate_use(&self, world: &Arc<World>, clicked_pos: BlockPos, mut held: ItemStack) {
        if held.is_empty() {
            return;
        }
        let target_block = world.get_block(&clicked_pos);
        // `ManualApplicationRecipe` / `create:item_application` on a placed block
        // (e.g. stripped log + brass ingot -> brass casing).
        if target_block.item_id != u16::MAX
            && let Some(target_item) = pumpkin_data::item::Item::from_id(target_block.item_id)
            && let Some(recipe) = item_application_recipe(target_item, held.item)
            && let Some((result_stack, _)) = recipe.results.first()
            && let Some(result_block) = Block::from_item_id(result_stack.item.id)
        {
            world.set_block_state(
                &clicked_pos,
                result_block.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
            consume_held(&mut held, recipe.keep_held_item);
            self.set_held_item(held);
            return;
        }
        // Simple block placement into replaceable air/foliage.
        if let Some(to_place) = Block::from_item_id(held.item.id)
            && is_replaceable(world, &clicked_pos)
        {
            world.set_block_state(
                &clicked_pos,
                to_place.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
            held.decrement(1);
            self.set_held_item(held);
        }
    }

    fn set_held_item(&self, stack: ItemStack) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held_item = stack;
        self.changed.store(true, Ordering::Relaxed);
    }

    fn swap_held(&self, world: &Arc<World>, player: &Arc<Player>, hand: Hand, incoming: ItemStack) {
        let previous = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.held_item.is_empty() && incoming.is_empty() {
                return;
            }
            std::mem::replace(&mut state.held_item, incoming)
        };
        let inventory = player.inventory();
        let slot_index = match hand {
            Hand::Right => inventory.get_selected_slot() as usize,
            Hand::Left => PlayerInventory::OFF_HAND_SLOT,
        };
        player.sync_hand_slot(slot_index, previous.clone());
        inventory.set_stack_in_hand(hand, previous);
        self.sync(world);
    }

    fn tick_deployer(&self, world: &Arc<World>, speed: i32) {
        let action = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.timer > 0 {
                state.timer -= speed;
                return;
            }
            match state.state {
                State::Waiting => {
                    if !state.overflow.is_empty() {
                        state.timer = speed * 10;
                        return;
                    }
                    if !state.held_item.is_empty() && !self.filtering.test(&state.held_item) {
                        let moved =
                            std::mem::replace(&mut state.held_item, ItemStack::EMPTY.clone());
                        state.overflow.push(moved);
                        state.timer = speed * 10;
                        drop(state);
                        self.sync(world);
                        return;
                    }
                    (
                        State::Waiting,
                        state.mode,
                        state.fist_bump,
                        state.redstone_locked,
                    )
                }
                State::Expanding => (State::Expanding, state.mode, state.fist_bump, false),
                State::Retracting => {
                    state.state = State::Waiting;
                    state.timer = TIMER_RETRACT;
                    drop(state);
                    self.sync(world);
                    return;
                }
                State::Dumping => return,
            }
        };

        let facing_dir = self.facing(world);
        match action.0 {
            State::Waiting => {
                if action.1 == Mode::Use && !self.should_activate_world(world, facing_dir) {
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .timer = speed * 10;
                    return;
                }
                if action.1 == Mode::Punch
                    && !action.2
                    && self.try_start_fist_bump(world, facing_dir)
                {
                    return;
                }
                if action.3 {
                    return;
                }
                self.start(world);
                self.sync(world);
            }
            State::Expanding => {
                if action.2 {
                    self.trigger_fist_bump(world, facing_dir);
                    return;
                }
                self.activate_world(world, facing_dir);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.state = State::Retracting;
                state.timer = TIMER_EXTEND;
                drop(state);
                self.sync(world);
            }
            State::Retracting | State::Dumping => {}
        }
    }
}

pub(in crate::mods::create) fn item_application_recipe(
    target: &pumpkin_data::item::Item,
    held: &pumpkin_data::item::Item,
) -> Option<&'static ProcessingRecipe> {
    pumpkin_data::mods::all_processing_recipes()
        .iter()
        .find(|recipe| {
            recipe.kind == "create:item_application"
                && recipe.ingredients.len() >= 2
                && recipe.ingredients[0].contains(&target)
                && recipe.ingredients[1].contains(&held)
        })
}

fn is_sandpaper(stack: &ItemStack) -> bool {
    is_item(stack, "create:sand_paper") || is_item(stack, "create:red_sand_paper")
}

fn consume_held(held: &mut ItemStack, keep_held: bool) {
    if keep_held {
        return;
    }
    if held.is_damageable() {
        let _ = held.damage_item(1);
    } else {
        held.decrement(1);
    }
}

fn tool_speed(stack: &ItemStack, block: &Block) -> f32 {
    let Some(tool) = stack.get_data_component::<ToolImpl>() else {
        return 1.0;
    };
    for rule in tool.rules.iter() {
        let matches = match &rule.blocks {
            pumpkin_data::data_component_impl::IDSet::Tag(tag) => {
                block.is_tagged_with(tag).unwrap_or(false)
            }
            pumpkin_data::data_component_impl::IDSet::IDs(ids) => ids.contains(&block),
        };
        if matches && let Some(speed) = rule.speed {
            return speed;
        }
    }
    tool.default_mining_speed.max(1.0)
}

impl KineticEntity for DeployerBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

/// `BeltDeployerCallbacks`: downward-facing `Mode::Use` deployer acting on a
/// belt or depot two blocks below.
impl BeltProcessor for DeployerBlockEntity {
    fn received(
        &self,
        world: &Arc<World>,
        item: &mut TransportedItemStack,
        _space: &BlockPos,
    ) -> (Processing, TransportedResult) {
        if self.speed() == 0.0 || self.facing(world) != BlockDirection::Down {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.mode == Mode::Punch {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        if state.state != State::Waiting {
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        if state.redstone_locked {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        if state.held_item.is_empty() {
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        if Self::recipe_for(&item.stack, &state.held_item).is_none() {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        drop(state);
        self.start(world);
        (Processing::Hold, TransportedResult::DoNothing)
    }

    fn held(
        &self,
        world: &Arc<World>,
        item: &mut TransportedItemStack,
        _space: &BlockPos,
    ) -> (Processing, TransportedResult) {
        if self.speed() == 0.0 || self.facing(world) != BlockDirection::Down {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        let (phase, timer, locked, held_item) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.state,
                state.timer,
                state.redstone_locked,
                state.held_item.clone(),
            )
        };
        if held_item.is_empty() {
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        let Some(recipe) = Self::recipe_for(&item.stack, &held_item) else {
            return (Processing::Pass, TransportedResult::DoNothing);
        };
        if phase == State::Retracting && timer == TIMER_EXTEND {
            let one = item.stack.copy_with_count(1);
            let outputs: Vec<TransportedItemStack> = apply_recipe_on(&one, recipe)
                .into_iter()
                .map(|stack| {
                    let mut copy = item.similar(stack);
                    copy.locked = false;
                    copy
                })
                .collect();
            item.clear_fan_processing();
            let mut left = item.clone();
            left.stack.decrement(1);
            let result = if outputs.is_empty() {
                if left.stack.is_empty() {
                    TransportedResult::Remove
                } else {
                    TransportedResult::Convert {
                        outputs: vec![left],
                        held: None,
                    }
                }
            } else {
                TransportedResult::Convert {
                    outputs,
                    held: (!left.stack.is_empty()).then_some(left),
                }
            };
            let mut next_held = held_item;
            consume_held(&mut next_held, recipe.keep_held_item);
            let broke = next_held.is_empty();
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.held_item = next_held;
            state.particle = Some(item.stack.clone());
            drop(state);
            let at = self.position.to_centered_f64();
            if broke {
                world.play_sound_fine(
                    Sound::EntityItemBreak,
                    SoundCategory::Blocks,
                    &at,
                    0.25,
                    1.0,
                );
            }
            world.play_sound_fine(
                Sound::EntityItemPickup,
                SoundCategory::Blocks,
                &at,
                0.25,
                0.75,
            );
            if recipe.kind == "create:sandpaper_polishing" {
                play_named_sound(
                    world,
                    SANDING_SHORT,
                    SoundCategory::Blocks,
                    &at,
                    0.35,
                    1.0,
                    None,
                );
            }
            self.changed.store(true, Ordering::Relaxed);
            return (Processing::Hold, result);
        }
        if phase == State::Waiting {
            if locked {
                return (Processing::Pass, TransportedResult::DoNothing);
            }
            self.start(world);
        }
        (Processing::Hold, TransportedResult::DoNothing)
    }
}

/// `DeployerItemHandler`: slots `0..overflow.len()` are extract-only overflow;
/// the last slot is `held_item`, filtered on insertion and protected on
/// extraction while matching the filter.
impl ItemHandler for DeployerBlockEntity {
    fn slots(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .overflow
            .len()
            + 1
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .overflow
            .get(slot)
            .cloned()
            .unwrap_or_else(|| state.held_item.clone())
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot < state.overflow.len() || !self.filtering.test(stack) || stack.is_empty() {
            return stack.clone();
        }
        let max = stack.get_max_stack_size();
        if state.held_item.is_empty() {
            let take = stack.item_count.min(max);
            if !simulate {
                state.held_item = stack.copy_with_count(take);
                self.changed.store(true, Ordering::Relaxed);
            }
            return stack.copy_with_count(stack.item_count - take);
        }
        if !can_stack(&state.held_item, stack) {
            return stack.clone();
        }
        let space = max.saturating_sub(state.held_item.item_count);
        let take = stack.item_count.min(space);
        if take == 0 {
            return stack.clone();
        }
        if !simulate {
            state.held_item.increment(take);
            self.changed.store(true, Ordering::Relaxed);
        }
        stack.copy_with_count(stack.item_count - take)
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot < state.overflow.len() {
            let entry = &mut state.overflow[slot];
            let take = amount.min(entry.item_count);
            if simulate {
                return entry.copy_with_count(take);
            }
            let out = entry.split(take);
            if state.overflow[slot].is_empty() {
                state.overflow.remove(slot);
            }
            self.changed.store(true, Ordering::Relaxed);
            return out;
        }
        if state.held_item.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        if !self.filtering.filter().is_empty() && self.filtering.test(&state.held_item) {
            return ItemStack::EMPTY.clone();
        }
        let take = amount.min(state.held_item.item_count);
        if simulate {
            return state.held_item.copy_with_count(take);
        }
        let out = state.held_item.split(take);
        self.changed.store(true, Ordering::Relaxed);
        out
    }

    fn slot_limit(&self, slot: usize) -> u8 {
        let stack = self.stack_in_slot(slot);
        if stack.is_empty() {
            64
        } else {
            stack.get_max_stack_size()
        }
    }

    fn is_item_valid(&self, _slot: usize, stack: &ItemStack) -> bool {
        self.filtering.test(stack)
    }
}

impl BlockEntity for DeployerBlockEntity {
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
        let speed = self.timer_speed();
        if speed != 0 {
            self.tick_deployer(world, speed);
        }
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
        nbt.put_string("Mode", state.mode.as_str().to_owned());
        nbt.put_string("State", state.state.as_str().to_owned());
        nbt.put_int("Timer", state.timer);
        nbt.put_bool("Powered", state.redstone_locked);
        if let Some(owner) = state.owner {
            nbt.put_uuid("Owner", owner);
        }
        let mut held_nbt = NbtCompound::new();
        if !state.held_item.is_empty() {
            state.held_item.write_item_stack(&mut held_nbt);
        }
        nbt.put_compound("HeldItem", held_nbt);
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
        nbt.put_bool("Fistbump", state.fist_bump);
        nbt.put_float("Reach", state.reach);
        if let Some(particle) = state.particle.take() {
            let mut item = NbtCompound::new();
            particle.write_item_stack(&mut item);
            nbt.put_compound("Particle", item);
        }
        drop(state);
        self.filtering.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        DEPLOYER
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
        let at = position.to_centered_f64();
        let (held, overflow) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                std::mem::replace(&mut state.held_item, ItemStack::EMPTY.clone()),
                std::mem::take(&mut state.overflow),
            )
        };
        if !held.is_empty() {
            world.drop_stack_at(at, Vector3::default(), held);
        }
        for stack in overflow {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
        self.filtering.destroy(world, position);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn belt_processor(&self) -> Option<&dyn BeltProcessor> {
        Some(self)
    }
}

/// The deployer block entity at `position`.
#[must_use]
pub fn deployer_at(world: &World, position: &BlockPos) -> Option<Arc<DeployerBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// Whether `cursor_pos` (block-local) lies on the front hand (> 0.75 along facing).
fn hit_on_hand(facing_dir: BlockDirection, cursor_pos: &Vector3<f32>) -> bool {
    let n = facing_dir.to_offset();
    let nx = f64::from(n.x);
    let ny = f64::from(n.y);
    let nz = f64::from(n.z);
    let dx = (f64::from(cursor_pos.x) - (0.5 - nx * 0.5)) * nx;
    let dy = (f64::from(cursor_pos.y) - (0.5 - ny * 0.5)) * ny;
    let dz = (f64::from(cursor_pos.z) - (0.5 - nz * 0.5)) * nz;
    (dx * dx + dy * dy + dz * dz).sqrt() > 0.75
}

/// Create's `DeployerBlock`.
pub struct DeployerBlock;

impl BlockMetadata for DeployerBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[DEPLOYER])
    }
}

impl BlockBehaviour for DeployerBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let look = args.player.get_entity().get_facing().to_block_direction();
        let face = if args.player.get_entity().is_sneaking() {
            look
        } else {
            look.opposite()
        };
        let preferred_axis = kinetics::blocks::preferred_axis(args.world, args.position)
            .filter(|axis| *axis != face.to_axis());
        let along_first = preferred_axis.map_or_else(
            || face.to_axis() != Axis::X,
            |axis| kinetics::rotation::axis_across(face, true) == axis,
        );
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(face)),
                ("axis_along_first", bool_str(along_first)),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
        if let Some(deployer) = deployer_at(args.world, args.position) {
            deployer.redstone_update(args.world);
        }
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        if let Some(deployer) = deployer_at(args.world, args.position) {
            deployer
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .owner = Some(args.player.gameprofile.id);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(deployer) = deployer_at(args.world, args.position) {
            deployer.redstone_update(args.world);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let Some(deployer) = deployer_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if !hit_on_hand(deployer.facing(args.world), args.hit.cursor_pos) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        deployer.swap_held(
            args.world,
            args.player,
            Hand::Right,
            ItemStack::EMPTY.clone(),
        );
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let Some(deployer) = deployer_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let on_hand = hit_on_hand(deployer.facing(args.world), args.hit.cursor_pos);
        if wrench::is_wrench(args.item_stack) {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if !args.player.get_entity().is_sneaking() && on_hand {
                deployer.change_mode(args.world);
                wrench::rotate_sound(args.world, args.position);
                return BlockActionResult::SuccessServer;
            }
            return wrench::use_on(&args);
        }
        if !on_hand {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let hand = if matches!(args.equipment_slot, EquipmentSlot::OffHand(_)) {
            Hand::Left
        } else {
            Hand::Right
        };
        deployer.swap_held(args.world, args.player, hand, args.item_stack.clone());
        BlockActionResult::Success
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(deployer) = deployer_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if deployer
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            deployer.sync(args.world);
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(deployer) = deployer_at(args.world, args.position) else {
            return;
        };
        if deployer
            .filtering
            .set_value_settings(args.world, args.position, args.settings)
        {
            deployer.sync(args.world);
        }
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::hit_on_hand;
    use pumpkin_data::BlockDirection;
    use pumpkin_util::math::vector3::Vector3;

    #[test]
    fn hand_hit_distinguishes_front_from_casing() {
        assert!(hit_on_hand(
            BlockDirection::North,
            &Vector3::new(0.5, 0.5, 0.1)
        ));
        assert!(!hit_on_hand(
            BlockDirection::North,
            &Vector3::new(0.5, 0.5, 0.8)
        ));
        assert!(hit_on_hand(
            BlockDirection::Down,
            &Vector3::new(0.5, 0.1, 0.5)
        ));
    }
}
