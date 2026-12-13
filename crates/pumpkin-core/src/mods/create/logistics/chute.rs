//! Create's chute: a block an item falls down through, from the inventory
//! above into the one below.
//!
//! `C:` is `com.simibubi.create.content.logistics.chute`. Encased fans
//! pulling and pushing through chutes are not ported: a chute falls back
//! on gravity, as vanilla does without one.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::{GameMode, Hand};
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::filter::{self, FilteringBehaviour};
use super::funnel;
use super::inventory::{
    self, ExtractionCountMode, Handler, ItemHandler, VersionedInventoryTracker,
};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs, NormalUseArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs, OnShortInteractArgs,
    OnStateReplacedArgs, PathComputationType, PlacedArgs, SetValueSettingsArgs,
    UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs, stop_vertical_movement_after_fall,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, is_replaceable, set_props};
use crate::mods::create::kinetics::belt;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

pub const CHUTE: &str = "create:chute";
pub const SMART_CHUTE: &str = "create:smart_chute";

/// `ChuteBlockEntity.getExtractionAmount`.
const EXTRACTION_AMOUNT: u8 = 16;
/// `getItemMotion` constants (chutes per second).
const GRAVITY: f32 = 4.0;
const FAN_SPEED_MODIFIER: f32 = 1.0 / 64.0;
const MAX_ITEM_SPEED: f32 = 20.0;

const HORIZONTAL: [BlockDirection; 4] = [
    BlockDirection::North,
    BlockDirection::South,
    BlockDirection::East,
    BlockDirection::West,
];

/// Create's `ChuteBlockEntity`, which the smart chute's extends: the item
/// on its way down.
pub struct ChuteBlockEntity {
    position: BlockPos,
    smart: bool,
    /// `item`.
    item: Mutex<ItemStack>,
    /// `itemPosition`: where in the chute the item is, from the top.
    item_position: Mutex<f32>,
    /// `pull`, `push`, `bottomAirFlowDistance`: fan airflow fields preserved
    /// across save/load.
    airflow: Mutex<[f32; 3]>,
    /// `canPickUpItems`: whether a belt or a landing item entity may go
    /// in, as of the last tick.
    can_pick_up: AtomicBool,
    /// `canActivate`: always for a chute, for a smart chute while nothing
    /// powers it, as of the last tick.
    active: AtomicBool,
    /// What the clients have yet to hear.
    changed: AtomicBool,
    tracker: VersionedInventoryTracker,
    filtering: FilteringBehaviour,
}

impl ChuteBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos, smart: bool) -> Self {
        Self {
            position,
            smart,
            item: Mutex::new(ItemStack::EMPTY.clone()),
            item_position: Mutex::new(0.0),
            airflow: Mutex::new([0.0; 3]),
            can_pick_up: AtomicBool::new(false),
            active: AtomicBool::new(true),
            changed: AtomicBool::new(false),
            tracker: VersionedInventoryTracker::default(),
            filtering: FilteringBehaviour::new(),
        }
    }

    pub(crate) fn read(nbt: &NbtCompound, position: BlockPos, smart: bool) -> Self {
        let chute = Self::new(position, smart);
        *chute
            .item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_compound("Item")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        *chute
            .item_position
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("ItemPosition").unwrap_or(0.0);
        *chute
            .airflow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = [
            nbt.get_float("Pull").unwrap_or(0.0),
            nbt.get_float("Push").unwrap_or(0.0),
            nbt.get_float("BottomAirFlowDistance").unwrap_or(0.0),
        ];
        if smart {
            chute.filtering.read_nbt(nbt);
        }
        chute
    }

    /// The item in the chute.
    pub(in crate::mods::create) fn item(&self) -> ItemStack {
        self.item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// `canDirectlyInsertCached`: whether the chute takes what a belt hands it.
    pub(in crate::mods::create) fn can_pick_up(&self) -> bool {
        self.can_pick_up.load(Ordering::Relaxed)
    }

    /// `canActivate`.
    fn can_activate(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// `canAcceptItem`: one item at a time, while the chute may move items and
    /// (for a smart chute) the filter accepts it.
    fn can_accept_item(&self, stack: &ItemStack) -> bool {
        self.can_activate() && self.item().is_empty() && (!self.smart || self.filtering.test(stack))
    }

    /// `SmartChuteBlockEntity.isExtracting`: true when pulling from a solid
    /// block above rather than another chute or empty air.
    fn is_extracting(&self, world: &World) -> bool {
        let above = self.position.up();
        !is_chute(world.get_block_state_id(&above)) && !is_replaceable(world, &above)
    }

    /// `setItem`: the item, where in the chute it is, and heard.
    fn set_item(&self, world: &Arc<World>, stack: ItemStack, insertion_pos: f32) {
        self.hold(stack, insertion_pos);
        self.flush(world);
    }

    /// `setItem` without the world: the next tick tells the clients.
    fn hold(&self, stack: ItemStack, insertion_pos: f32) {
        *self
            .item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = stack;
        *self
            .item_position
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = insertion_pos;
        self.tracker.reset();
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `notifyUpdate`.
    fn flush(&self, world: &Arc<World>) {
        if self.changed.swap(false, Ordering::Relaxed)
            && let Some(entity) = world.get_block_entity(&self.position)
        {
            world.update_block_entity(&entity);
        }
    }

    /// `canDirectlyInsert`: an open chute no chute above leads into.
    fn can_directly_insert(&self, world: &Arc<World>) -> bool {
        let state = world.get_block_state_id(&self.position);
        is_chute(state)
            && chute_facing(world.get_block_state_id(&self.position.up()))
                != Some(BlockDirection::Down)
            && is_open_chute(state)
    }

    /// `grabCapability`: the inventory beside the chute, if a chute may
    /// move items with it. A chute beside a chute is no inventory, except
    /// for a smart chute below one whose item is on its way down.
    fn handler_beside(
        world: &Arc<World>,
        position: &BlockPos,
        side: BlockDirection,
    ) -> Option<Handler> {
        if let Some(chute) = chute_at(world, position) {
            return (side == BlockDirection::Down && chute.smart).then_some(chute as Handler);
        }
        inventory::handler_at(world, position)
    }

    /// `getExtractionAmount`: 16 from a chute, or the smart chute's filter count.
    fn extraction_amount(&self, world: &World) -> u8 {
        if self.smart {
            self.filtering.smart_chute_amount(self.is_extracting(world))
        } else {
            EXTRACTION_AMOUNT
        }
    }

    /// `getExtractionMode`: `UpTo` for a chute, or the smart chute's filter mode.
    fn extraction_mode(&self, world: &World) -> ExtractionCountMode {
        if self.smart {
            self.filtering.smart_chute_mode(self.is_extracting(world))
        } else {
            ExtractionCountMode::UpTo
        }
    }

    /// `getTargetChute`: the chute the item leaves into, below or beside
    /// below for a chute that leads sideways.
    fn target_chute(&self, world: &Arc<World>, direction: BlockDirection) -> Option<Arc<Self>> {
        let mut at = self.position.down();
        if direction.to_axis() != Axis::Y {
            at = at.offset(direction.opposite().to_offset());
        }
        is_chute(world.get_block_state_id(&at))
            .then(|| chute_at(world, &at))
            .flatten()
    }

    /// `handleInput`: what the inventory beside the chute gives, when the
    /// chute takes it; it waits for the inventory to change otherwise.
    fn handle_input(&self, world: &Arc<World>, from: &BlockPos, handler: &Handler, start: f32) {
        if !self.can_activate() || self.tracker.still_waiting(handler.as_ref(), *from) {
            return;
        }
        let extracted = inventory::extract(
            handler.as_ref(),
            |stack| self.can_accept_item(stack),
            self.extraction_mode(world),
            self.extraction_amount(world),
            false,
        );
        if extracted.is_empty() {
            self.tracker.await_new_version(handler.as_ref(), *from);
            return;
        }
        self.set_item(world, extracted, start);
    }

    /// `handleDownwardOutput`: whether the item may go on down, and unless
    /// `simulate` does: into the inventory or the chute below, or out into
    /// the world.
    fn handle_downward_output(&self, world: &Arc<World>, simulate: bool) -> bool {
        let state = world.get_block_state_id(&self.position);
        let Some(direction) = chute_facing(state) else {
            return false;
        };
        if !self.can_activate() {
            return false;
        }
        let below = self.position.down();
        if let Some(handler) = Self::handler_beside(world, &below, BlockDirection::Down) {
            if self.tracker.still_waiting(handler.as_ref(), below) {
                return false;
            }
            let held = self.item();
            let remainder = inventory::insert_stacked(handler.as_ref(), &held, simulate);
            if !simulate {
                let position = *self
                    .item_position
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.set_item(world, remainder.clone(), position);
            }
            if remainder.item_count != held.item_count {
                return true;
            }
            self.tracker.await_new_version(handler.as_ref(), below);
            if direction == BlockDirection::Down {
                return false;
            }
        }
        if let Some(target) = self.target_chute(world, direction) {
            let held = self.item();
            let can_insert = target.can_accept_item(&held);
            if !simulate && can_insert {
                target.set_item(
                    world,
                    held,
                    if direction == BlockDirection::Down {
                        1.0
                    } else {
                        0.51
                    },
                );
                self.set_item(world, ItemStack::EMPTY.clone(), 0.0);
            }
            return can_insert;
        }
        // A chute that leads sideways cannot drop items, nor can a vertical
        // chute drop through a downward-facing funnel or solid block below.
        if direction.to_axis() != Axis::Y
            || funnel::funnel_facing(world.get_block_state_id(&below)) == Some(BlockDirection::Down)
            || world.get_block_state(&below).is_solid()
        {
            return false;
        }
        if !simulate {
            let mut at = self.position.to_centered_f64();
            at.y -= 0.75;
            world.drop_stack_at(at, Vector3::new(0.0, -0.25, 0.0), self.item());
            self.set_item(world, ItemStack::EMPTY.clone(), 0.0);
        }
        true
    }

    /// `ChuteBlockEntity.getItemMotion`: blocks per tick; positive when fans
    /// lift items up, negative when falling under gravity or pushed down.
    #[must_use]
    fn item_motion(&self) -> f32 {
        let [pull, push, _] = *self
            .airflow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let motion = (push + pull) * FAN_SPEED_MODIFIER;
        let clamped = motion.clamp(-MAX_ITEM_SPEED, MAX_ITEM_SPEED);
        (clamped + if motion <= 0.0 { -GRAVITY } else { 0.0 }) / 20.0
    }

    /// `getInputChutes`: chutes feeding into this one from above or diagonally above.
    fn input_chutes(&self, world: &Arc<World>) -> Vec<Arc<Self>> {
        let mut inputs = Vec::new();
        for side in BlockDirection::all() {
            if side == BlockDirection::Down {
                continue;
            }
            let at = if side == BlockDirection::Up {
                self.position.up()
            } else {
                self.position.up().offset(side.to_offset())
            };
            let state = world.get_block_state_id(&at);
            if !is_chute(state) {
                continue;
            }
            let expected = if side == BlockDirection::Up {
                BlockDirection::Down
            } else {
                side
            };
            if chute_facing(state) == Some(expected)
                && let Some(chute) = chute_at(world, &at)
            {
                inputs.push(chute);
            }
        }
        inputs
    }

    /// `ChuteBlockEntity.updatePull`: recomputes suction from a fan above or
    /// input chutes and propagates down the chute column.
    pub(in crate::mods::create) fn update_pull(&self, world: &Arc<World>) {
        let above = self.position.up();
        let fan_pull = crate::mods::create::kinetics::machines::fan::fan_at(world, &above)
            .filter(|fan| fan.origin_side(world) == BlockDirection::Down)
            .map(|fan| fan.speed());
        let total = fan_pull.unwrap_or_else(|| {
            self.input_chutes(world)
                .into_iter()
                .map(|input| {
                    input
                        .airflow
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)[0]
                })
                .sum()
        });
        let changed = {
            let mut airflow = self
                .airflow
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if (airflow[0] - total).abs() < f32::EPSILON {
                false
            } else {
                airflow[0] = total;
                true
            }
        };
        if !changed {
            return;
        }
        self.changed.store(true, Ordering::Relaxed);
        let state = world.get_block_state_id(&self.position);
        if let Some(dir) = chute_facing(state)
            && let Some(target) = self.target_chute(world, dir)
        {
            target.update_pull(world);
        }
    }

    /// `ChuteBlockEntity.updatePush`: recomputes upward push from a fan below
    /// or target chute below and propagates up the chute column.
    pub(in crate::mods::create) fn update_push(&self, world: &Arc<World>, branch_count: usize) {
        let below = self.position.down();
        let fan_push = crate::mods::create::kinetics::machines::fan::fan_at(world, &below)
            .filter(|fan| fan.origin_side(world) == BlockDirection::Up)
            .map(|fan| fan.speed());
        let total = fan_push.unwrap_or_else(|| {
            let state = world.get_block_state_id(&self.position);
            chute_facing(state)
                .and_then(|dir| self.target_chute(world, dir))
                .map_or(0.0, |target| {
                    let push = target
                        .airflow
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)[1];
                    push / branch_count.max(1) as f32
                })
        });
        let changed = {
            let mut airflow = self
                .airflow
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if (airflow[1] - total).abs() < f32::EPSILON {
                false
            } else {
                airflow[1] = total;
                true
            }
        };
        if !changed {
            return;
        }
        self.changed.store(true, Ordering::Relaxed);
        let inputs = self.input_chutes(world);
        let branches = inputs.len().max(1);
        for input in inputs {
            input.update_push(world, branches);
        }
    }

    /// `ChuteBlockEntity.handleUpwardOutput`: delivers a lifted stack into an
    /// inventory above, an upward-flowing input chute, or pops it out the top.
    fn handle_upward_output(&self, world: &Arc<World>, simulate: bool) -> bool {
        if !self.can_activate() {
            return false;
        }
        let above = self.position.up();
        if is_open_chute(world.get_block_state_id(&self.position))
            && let Some(handler) = Self::handler_beside(world, &above, BlockDirection::Up)
        {
            if self.tracker.still_waiting(handler.as_ref(), above) {
                return false;
            }
            let held = self.item();
            let remainder = inventory::insert_stacked(handler.as_ref(), &held, simulate);
            if !simulate {
                let pos = *self
                    .item_position
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.set_item(world, remainder.clone(), pos);
            }
            if remainder.item_count != held.item_count {
                return true;
            }
            self.tracker.await_new_version(handler.as_ref(), above);
            return false;
        }

        let inputs = self.input_chutes(world);
        let best = inputs
            .iter()
            .filter(|chute| chute.can_accept_item(&self.item()) && chute.item_motion() >= 0.0)
            .max_by(|a, b| a.item_motion().total_cmp(&b.item_motion()));
        if let Some(target) = best {
            if !simulate {
                target.set_item(world, self.item(), 0.0);
                self.set_item(world, ItemStack::EMPTY.clone(), 0.0);
            }
            return true;
        }

        if funnel::funnel_facing(world.get_block_state_id(&above)) == Some(BlockDirection::Up)
            || world
                .get_block_state(&above)
                .is_side_solid(BlockDirection::Down)
            || !inputs.is_empty()
        {
            return false;
        }
        if !simulate {
            let mut at = self.position.to_centered_f64();
            at.y += 0.5;
            world.drop_stack_at(
                at,
                Vector3::new(0.0, f64::from(self.item_motion() * 2.0), 0.0),
                self.item(),
            );
            self.set_item(world, ItemStack::EMPTY.clone(), 0.0);
        }
        true
    }
}

/// `ChuteItemHandler`: the item in the chute, one slot.
impl ItemHandler for ChuteBlockEntity {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, _slot: usize) -> ItemStack {
        self.item()
    }

    fn insert(&self, _slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if !self.can_accept_item(stack) {
            return stack.clone();
        }
        let max = stack.get_max_stack_size();
        if stack.item_count <= max {
            if !simulate {
                self.hold(stack.clone(), 1.0);
            }
            return ItemStack::EMPTY.clone();
        }
        if !simulate {
            self.hold(stack.copy_with_count(max), 1.0);
        }
        stack.copy_with_count(stack.item_count - max)
    }

    fn extract(&self, _slot: usize, amount: u8, simulate: bool) -> ItemStack {
        let mut item = self
            .item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if simulate {
            return item.copy_with_count(amount.min(item.item_count));
        }
        let split = item.split(amount);
        drop(item);
        self.changed.store(true, Ordering::Relaxed);
        split
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        let held = self.item();
        if held.is_empty() {
            64
        } else {
            held.get_max_stack_size()
        }
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl BlockEntity for ChuteBlockEntity {
    /// `ChuteBlockEntity.tick`: the item falls, and the one above comes in.
    fn tick(&self, world: &Arc<World>) {
        self.flush(world);
        self.can_pick_up
            .store(self.can_directly_insert(world), Ordering::Relaxed);
        if self.smart {
            self.active.store(
                mods::state_prop(world.get_block_state_id(&self.position), "powered")
                    != Some("true"),
                Ordering::Relaxed,
            );
        }
        let motion = self.item_motion();
        if self.item().is_empty() {
            if motion < 0.0 {
                let above = self.position.up();
                if let Some(handler) = Self::handler_beside(world, &above, BlockDirection::Up) {
                    self.handle_input(world, &above, &handler, 1.0);
                }
            } else if motion > 0.0 {
                let below = self.position.down();
                if let Some(handler) = Self::handler_beside(world, &below, BlockDirection::Down) {
                    self.handle_input(world, &below, &handler, 0.0);
                }
            }
            return;
        }
        let position = *self
            .item_position
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = position + motion;
        if motion < 0.0 {
            if next < 0.5 {
                if !self.handle_downward_output(world, true) {
                    next = 0.5;
                } else if next < 0.0 {
                    self.handle_downward_output(world, false);
                    return;
                }
            }
        } else if motion > 0.0 && next > 0.5 {
            if !self.handle_upward_output(world, true) {
                next = 0.5;
            } else if next > 1.0 {
                self.handle_upward_output(world, false);
                return;
            }
        }
        *self
            .item_position
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let item = self.item();
        let mut saved = NbtCompound::new();
        if !item.is_empty() {
            item.write_item_stack(&mut saved);
        }
        nbt.put_compound("Item", saved);
        nbt.put_float(
            "ItemPosition",
            *self
                .item_position
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let [pull, push, bottom_distance] = *self
            .airflow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_float("Pull", pull);
        nbt.put_float("Push", push);
        nbt.put_float("BottomAirFlowDistance", bottom_distance);
        if self.smart {
            self.filtering.write_nbt(nbt);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position, false)
    }

    fn resource_location(&self) -> &'static str {
        if self.smart { SMART_CHUTE } else { CHUTE }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `destroy`: the item in the chute drops.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let item = std::mem::replace(
            &mut *self
                .item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            ItemStack::EMPTY.clone(),
        );
        if !item.is_empty() {
            world.drop_stack_at(self.position.to_centered_f64(), Vector3::default(), item);
        }
        if self.smart {
            self.filtering.destroy(world, &self.position);
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The chute at `position`.
#[must_use]
pub fn chute_at(world: &World, position: &BlockPos) -> Option<Arc<ChuteBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// The chute among block entities, if `entity` is one.
#[must_use]
pub fn as_chute(entity: &Arc<dyn BlockEntity>) -> Option<Arc<ChuteBlockEntity>> {
    inventory::downcast_block_entity(entity)
}

/// `AbstractChuteBlock.isChute`.
pub(crate) fn is_chute(state: BlockStateId) -> bool {
    matches!(Block::from_state_id(state).name, CHUTE | SMART_CHUTE)
}

/// `AbstractChuteBlock.getChuteFacing`: where a chute leads; downwards
/// for the smart chute.
#[must_use]
pub(crate) fn chute_facing(state: BlockStateId) -> Option<BlockDirection> {
    if !is_chute(state) {
        return None;
    }
    mods::state_prop(state, "facing")
        .and_then(crate::mods::create::contraption::direction)
        .or(Some(BlockDirection::Down))
}

/// `ChuteBlock.isOpen`: a chute is open at the top when it leads down, or
/// where chutes from the side meet.
#[must_use]
fn is_open_chute(state: BlockStateId) -> bool {
    chute_facing(state) == Some(BlockDirection::Down)
        || mods::state_prop(state, "shape") == Some("intersection")
}

/// `ChuteBlock.updateChuteState`: a chute's facing and shape from the
/// chutes that lead into it from above; another block keeps its state.
fn update_chute_state(world: &World, position: &BlockPos, state: BlockStateId) -> BlockStateId {
    let block = Block::from_state_id(state);
    let Some(facing) = chute_facing(state) else {
        return state;
    };
    if mods::state_prop(state, "shape").is_none() {
        return state;
    }
    let shape = mods::state_prop(state, "shape").unwrap_or("normal");
    let vertical = facing == BlockDirection::Down;
    if !vertical {
        let target = position.down().offset(facing.opposite().to_offset());
        if !is_chute(world.get_block_state_id(&target)) {
            return set_props(block, state, &[("facing", "down"), ("shape", "normal")]);
        }
    }
    let mut connected = [false; 4];
    let mut amount = 0;
    for (slot, direction) in HORIZONTAL.iter().enumerate() {
        connected[slot] =
            chute_facing(world.get_block_state_id(&position.up().offset(direction.to_offset())))
                == Some(*direction);
        amount += usize::from(connected[slot]);
    }
    let above_state = world.get_block_state_id(&position.up());
    let above = chute_facing(above_state);
    let above_funnel_down = funnel::is_regular_funnel(above_state)
        && funnel::funnel_facing(above_state) == Some(BlockDirection::Down);
    let leads_in = HORIZONTAL
        .iter()
        .position(|direction| *direction == facing)
        .is_some_and(|slot| connected[slot]);
    let shape = if amount == 0 {
        if vertical {
            if shape == "intersection" {
                "normal"
            } else {
                shape
            }
        } else {
            "intersection"
        }
    } else if vertical || (connected[0] && connected[1]) || (connected[2] && connected[3]) {
        "intersection"
    } else if amount == 1 && leads_in && above != Some(BlockDirection::Down) && !above_funnel_down {
        if shape == "encased" {
            "encased"
        } else {
            "normal"
        }
    } else {
        "intersection"
    };
    set_props(
        block,
        state,
        &[("facing", direction_name(facing)), ("shape", shape)],
    )
}

/// `updateDiagonalNeighbour`: the chute this one leads into looks at its
/// own shape again a tick later.
fn update_diagonal_neighbour(world: &Arc<World>, position: &BlockPos, state: BlockStateId) {
    if !is_chute(state) {
        return;
    }
    let mut at = position.down();
    if let Some(facing) = chute_facing(state)
        && facing.to_axis() != Axis::Y
    {
        at = at.offset(facing.opposite().to_offset());
    }
    schedule_chute_tick(world, &at);
}

/// `scheduleTick(pos, this, 1)` on the chute at `at`.
fn schedule_chute_tick(world: &Arc<World>, at: &BlockPos) {
    let state = world.get_block_state_id(at);
    if is_chute(state) {
        world.schedule_block_tick(Block::from_state_id(state), *at, 1, TickPriority::Normal);
    }
}

/// `AbstractChuteBlock.updateEntityAfterFallOn`: an item entity that lands
/// on a chute goes into it.
fn item_lands(world: &Arc<World>, entity: &dyn EntityBase) {
    let Some(item) = entity.cast_any().downcast_ref::<ItemEntity>() else {
        return;
    };
    let base = entity.get_entity();
    let at = base
        .pos
        .load()
        .add(&Vector3::new(0.0, 0.5, 0.0))
        .floor_to_i32();
    let chute = BlockPos(at).down();
    let Some(input) = belt::direct_input_at(world, &chute) else {
        return;
    };
    if !belt::can_insert_from_side(&input, world, BlockDirection::Up) {
        return;
    }
    let mut stack = item
        .get_item_stack()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let taken = std::mem::replace(&mut *stack, ItemStack::EMPTY.clone());
    let remainder = belt::insert_from_side(&input, world, &taken, BlockDirection::Up);
    if remainder.is_empty() {
        drop(stack);
        base.remove();
    } else {
        *stack = remainder;
    }
}

/// `useWithoutItem`: an empty hand takes the item out.
fn take_item(world: &Arc<World>, position: &BlockPos, player: &Arc<Player>) -> BlockActionResult {
    let Some(chute) = chute_at(world, position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let item = std::mem::replace(
        &mut *chute
            .item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        ItemStack::EMPTY.clone(),
    );
    if item.is_empty() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    chute.changed.store(true, Ordering::Relaxed);
    offer_or_drop_stack(player.as_ref(), item);
    BlockActionResult::Success
}

/// `IWrenchable.onWrenched` of the chute, where the wrench cycles the shape
/// instead of the facing; a sneaking player takes the block off.
fn wrench_chute(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    item: &ItemStack,
    state: BlockStateId,
) -> BlockActionResult {
    if player.get_entity().is_sneaking() {
        return wrench::sneaked(world, player, Block::from_state_id(state), position, item);
    }
    let shape = mods::state_prop(state, "shape").unwrap_or("normal");
    if shape == "intersection" {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let down = chute_facing(state) == Some(BlockDirection::Down);
    let new = if shape == "encased" {
        Some("normal")
    } else if down {
        Some(if shape == "normal" {
            "window"
        } else {
            "normal"
        })
    } else {
        None
    };
    if let Some(new) = new {
        world.set_block_state(
            position,
            set_props(Block::from_state_id(state), state, &[("shape", new)]),
            BlockFlags::NOTIFY_ALL,
        );
    }
    BlockActionResult::Success
}

/// `AbstractChuteBlock.onRemove`: the chutes that led into this one, and the
/// one it led into, look at their shapes again.
fn on_chute_replaced(args: &OnStateReplacedArgs<'_>) {
    if Block::from_state_id(args.old_state_id).id
        == Block::from_state_id(args.world.get_block_state_id(args.position)).id
    {
        return;
    }
    update_diagonal_neighbour(args.world, args.position, args.old_state_id);
    for direction in HORIZONTAL {
        schedule_chute_tick(
            args.world,
            &args.position.up().offset(direction.to_offset()),
        );
    }
}

/// Create's `ChuteItem`: right-clicking the side of a chute places a diagonal
/// chute above that side, or bends a downward chute already standing there.
pub struct ChuteItem;

impl ItemMetadata for ChuteItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[CHUTE])
    }
}

impl ItemBehaviour for ChuteItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() || player.get_entity().is_sneaking() || face.to_axis() == Axis::Y {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        if !is_chute(world.get_block_state_id(&location)) {
            return BlockActionResult::Pass;
        }
        let target_pos = location.offset(face.to_offset()).up();
        if !world.is_in_build_limit(target_pos) || world.is_in_spawn_protection(player, &target_pos)
        {
            return BlockActionResult::Fail;
        }
        let (target_block, target_state) = world.get_block_and_state(&target_pos);
        if is_replaceable(&world, &target_pos) {
            let above = world.get_block_state_id(&target_pos.up());
            if is_chute(above) && chute_facing(above) != Some(BlockDirection::Down) {
                return BlockActionResult::Fail;
            }
            let Some(chute_block) = Block::from_item_id(item.item.id) else {
                return BlockActionResult::Pass;
            };
            let waterlogged = target_state.id == Block::WATER.default_state.id;
            let state = set_props(
                chute_block,
                chute_block.default_state.id,
                &[
                    ("facing", direction_name(face)),
                    ("waterlogged", bool_str(waterlogged)),
                ],
            );
            let state = update_chute_state(&world, &target_pos, state);
            for shape in BlockState::from_id(state).get_block_collision_shapes_at(&target_pos) {
                if !world
                    .get_entities_at_box(&shape.at_pos(target_pos))
                    .is_empty()
                {
                    return BlockActionResult::Fail;
                }
            }
            world.set_block_state(&target_pos, state, BlockFlags::NOTIFY_ALL);
            world.play_sound_fine(
                Sound::BlockNetheriteBlockPlace,
                SoundCategory::Blocks,
                &target_pos.to_centered_f64(),
                1.0,
                0.8,
            );
            if player.gamemode.load() != GameMode::Creative {
                item.decrement(1);
            }
            return BlockActionResult::Success;
        }
        if target_block.name == CHUTE && chute_facing(target_state.id) == Some(BlockDirection::Down)
        {
            let state = set_props(
                target_block,
                target_state.id,
                &[("facing", direction_name(face))],
            );
            let updated = update_chute_state(&world, &target_pos, state);
            world.set_block_state(&target_pos, updated, BlockFlags::NOTIFY_ALL);
            update_diagonal_neighbour(&world, &target_pos, updated);
            return BlockActionResult::Success;
        }
        BlockActionResult::Fail
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `ChuteBlock`.
pub struct ChuteBlock;

impl BlockMetadata for ChuteBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CHUTE])
    }
}

impl BlockBehaviour for ChuteBlock {
    /// `getStateForPlacement`: on a chute's side it leads on sideways from
    /// there, unless the player sneaks.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut state = set_props(
            args.block,
            args.block.default_state.id,
            &[("waterlogged", bool_str(args.replacing.water_source()))],
        );
        let clicked = args.direction.opposite();
        if clicked.to_axis() != Axis::Y && !args.player.get_entity().is_sneaking() {
            state = set_props(args.block, state, &[("facing", direction_name(clicked))]);
            state = update_chute_state(args.world, args.position, state);
        }
        state
    }

    /// `canSurvive`: not under a chute that leads sideways.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let above = args.block_accessor.get_block_state(&args.position.up());
        !is_chute(above.id) || chute_facing(above.id) == Some(BlockDirection::Down)
    }

    /// `onPlace`.
    fn placed(&self, args: PlacedArgs<'_>) {
        update_diagonal_neighbour(args.world, args.position, args.state_id);
    }

    /// `updateShape`: the chute follows what stands above it.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.direction != BlockDirection::Up {
            return args.state_id;
        }
        update_chute_state(args.world, args.position, args.state_id)
    }

    /// `onRemove`: the chutes that led into this one, and the one it led
    /// into, look at their shapes again.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        on_chute_replaced(&args);
    }

    /// `tick`.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let updated = update_chute_state(args.world, args.position, state);
        if updated != state {
            args.world
                .set_block_state(args.position, updated, BlockFlags::NOTIFY_ALL);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        take_item(args.world, args.position, args.player)
    }

    /// `useItemOn`: an industrial iron block encases the chute, the wrench
    /// cycles its shape.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        let shape = mods::state_prop(state, "shape").unwrap_or("normal");
        if wrench::is_wrench(args.item_stack) {
            return wrench_chute(
                args.world,
                args.position,
                args.player,
                args.item_stack,
                state,
            );
        }
        if is_item(args.item_stack, "create:industrial_iron_block")
            && !matches!(shape, "intersection" | "encased")
        {
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("shape", "encased")]),
                BlockFlags::NOTIFY_ALL,
            );
            args.world.play_sound_fine(
                Sound::BlockNetheriteBlockHit,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                0.5,
                1.05,
            );
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        stop_vertical_movement_after_fall(args.entity);
        let world = args.entity.get_entity().world.load_full();
        item_lands(&world, args.entity);
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// `SmartChuteFilterSlotPositioning`: horizontal sides, voxel `(8, 11, 15.5)`.
fn smart_chute_slot_hit(side: BlockDirection, cursor_pos: &Vector3<f32>) -> bool {
    filter::offset_for_horizontal(side, 8.0, 11.0, 15.5)
        .is_some_and(|offset| filter::hit_within(cursor_pos, offset))
}

fn try_smart_chute_filter_click(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    side: BlockDirection,
    cursor_pos: &Vector3<f32>,
    hand: Hand,
    held: &ItemStack,
) -> Option<BlockActionResult> {
    if player.get_entity().is_sneaking()
        || !player.may_build()
        || !filter::can_short_interact(held)
        || !smart_chute_slot_hit(side, cursor_pos)
    {
        return None;
    }
    let chute = chute_at(world, position)?;
    let show_count = chute.is_extracting(world);
    if chute.filtering.is_count_visible(show_count) {
        return Some(BlockActionResult::Success);
    }
    if chute
        .filtering
        .on_short_interact(world, position, player, hand)
    {
        chute.tracker.reset();
        if let Some(entity) = world.get_block_entity(position) {
            world.update_block_entity(&entity);
        }
    }
    Some(BlockActionResult::Success)
}

/// Create's `SmartChuteBlock`: a chute that works only without power.
pub struct SmartChuteBlock;

impl BlockMetadata for SmartChuteBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[SMART_CHUTE])
    }
}

impl BlockBehaviour for SmartChuteBlock {
    /// `getStateForPlacement`: powered by what already signals it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        set_props(
            args.block,
            args.block.default_state.id,
            &[(
                "powered",
                bool_str(block_receives_redstone_power(args.world, args.position)),
            )],
        )
    }

    /// `onPlace`.
    fn placed(&self, args: PlacedArgs<'_>) {
        update_diagonal_neighbour(args.world, args.position, args.state_id);
    }

    /// `onRemove`.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        on_chute_replaced(&args);
    }

    /// `neighborChanged`: the power is read a tick later.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    /// `tick`: `POWERED` follows the signal.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = mods::state_prop(state, "powered") == Some("true");
        if powered != block_receives_redstone_power(args.world, args.position) {
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("powered", bool_str(!powered))]),
                BlockFlags::NOTIFY_LISTENERS,
            );
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(result) = try_smart_chute_filter_click(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            args.hit.cursor_pos,
            Hand::Right,
            ItemStack::EMPTY,
        ) {
            return result;
        }
        take_item(args.world, args.position, args.player)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let hand = if matches!(args.equipment_slot, EquipmentSlot::OffHand(_)) {
            Hand::Left
        } else {
            Hand::Right
        };
        if let Some(result) = try_smart_chute_filter_click(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            args.hit.cursor_pos,
            hand,
            args.item_stack,
        ) {
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(chute) = chute_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if chute
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            chute.tracker.reset();
            if let Some(entity) = args.world.get_block_entity(args.position) {
                args.world.update_block_entity(&entity);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(chute) = chute_at(args.world, args.position) else {
            return;
        };
        if chute
            .filtering
            .set_value_settings(args.world, args.position, args.settings)
        {
            chute.tracker.reset();
            if let Some(entity) = args.world.get_block_entity(args.position) {
                args.world.update_block_entity(&entity);
            }
        }
    }

    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        stop_vertical_movement_after_fall(args.entity);
        let world = args.entity.get_entity().world.load_full();
        item_lands(&world, args.entity);
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}
