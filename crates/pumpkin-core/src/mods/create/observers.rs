//! Create's content observer (`SmartObserverBlock`) and threshold switch
//! (`ThresholdSwitchBlock` / `create:stockpile_switch`).
//!
//! Ported from `com.simibubi.create.content.redstone.smartObserver`,
//! `thresholdSwitch`, and `DirectedDirectionalBlock` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockStateId, FacingExt, HorizontalFacingExt, mods,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::decoration::{direction_name, facing_of, flag, set_props};
use super::fluids;
use super::kinetics::{belt, chain_conveyor};
use super::logistics::filter::{self, FilteringBehaviour};
use super::logistics::inventory::{self, ExtractionCountMode};
use super::wrench;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetRedstonePowerArgs, OnPlaceArgs,
    OnScheduledTickArgs, OnShortInteractArgs, OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::world::World;

/// Block / BE IDs.
pub const CONTENT_OBSERVER: &str = "create:content_observer";
pub const STOCKPILE_SWITCH: &str = "create:stockpile_switch";

/// C2S packet channel (`AllPackets.CONFIGURE_STOCKSWITCH`).
pub const CONFIGURE_STOCKSWITCH: &str = "create:configure_stockswitch";

// ---------------------------------------------------------------------------
// Shared `DirectedDirectionalBlock` helpers
// ---------------------------------------------------------------------------

/// `DirectedDirectionalBlock.getTargetDirection(state)`.
#[must_use]
pub fn target_direction(state: BlockStateId) -> BlockDirection {
    match mods::state_prop(state, "target") {
        Some("ceiling") => BlockDirection::Up,
        Some("floor") => BlockDirection::Down,
        _ => facing_of(state).unwrap_or(BlockDirection::North),
    }
}

fn directed_state_from_dir(
    block: &Block,
    base: BlockStateId,
    dir: BlockDirection,
    fallback_horiz: BlockDirection,
) -> BlockStateId {
    let (target, facing) = match dir {
        BlockDirection::Up => ("ceiling", fallback_horiz),
        BlockDirection::Down => ("floor", fallback_horiz),
        h => ("wall", h),
    };
    set_props(
        block,
        base,
        &[("target", target), ("facing", direction_name(facing))],
    )
}

fn has_observable_target(world: &World, pos: &BlockPos, side: BlockDirection) -> bool {
    let name = world.get_block(pos).name;
    inventory::has_handler_at(world, pos)
        || fluids::has_fluid_handler_at(world, pos, side)
        || matches!(
            name,
            "create:belt"
                | "create:chain_conveyor"
                | "create:fluid_pipe"
                | "create:encased_fluid_pipe"
                | "create:glass_fluid_pipe"
                | "create:andesite_funnel"
                | "create:brass_funnel"
                | "create:andesite_belt_funnel"
                | "create:brass_belt_funnel"
        )
}

// ---------------------------------------------------------------------------
// Content Observer (`SmartObserverBlock` / `SmartObserverBlockEntity`)
// ---------------------------------------------------------------------------

/// Create's `SmartObserverBlockEntity` (`create:content_observer`).
pub struct SmartObserverBlockEntity {
    position: BlockPos,
    turn_off_ticks: Mutex<i32>,
    filtering: FilteringBehaviour,
}

impl SmartObserverBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            turn_off_ticks: Mutex::new(0),
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.turn_off_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("TurnOff").unwrap_or(0).max(0);
        be.filtering.read_nbt(nbt);
        be
    }

    #[must_use]
    pub const fn filtering(&self) -> &FilteringBehaviour {
        &self.filtering
    }

    /// Pulses the observer on for `ticks` ticks (`SmartObserverBlockEntity.activate`).
    pub fn activate(&self, world: &Arc<World>, ticks: i32) {
        *self
            .turn_off_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ticks;
        let (block, state) = world.get_block_and_state(&self.position);
        if block.name == CONTENT_OBSERVER && !flag(state.id, "powered") {
            let next = set_props(block, state.id, &[("powered", "true")]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            world.update_neighbors(&self.position, None);
        }
    }

    /// Reads total matching item count from the observed inventory (for `DisplayLink` `count_items`).
    #[must_use]
    pub fn count_matching_items(&self, world: &Arc<World>) -> i32 {
        let dir = target_direction(world.get_block_state_id(&self.position));
        let target = self.position.offset(dir.to_offset());
        let Some(handler) = inventory::handler_at(world, &target) else {
            return 0;
        };
        let mut total = 0i32;
        for slot in 0..handler.slots() {
            let s = handler.stack_in_slot(slot);
            if !s.is_empty() && self.filtering.test(&s) {
                total = total.saturating_add(i32::from(s.item_count));
            }
        }
        total
    }

    /// Reads total matching fluid mB from the observed fluid handler (for `DisplayLink` `count_fluids`).
    #[must_use]
    pub fn count_matching_fluids(&self, world: &Arc<World>) -> i32 {
        let dir = target_direction(world.get_block_state_id(&self.position));
        let target = self.position.offset(dir.to_offset());
        let Some(handler) = fluids::fluid_handler_at(world, &target, None) else {
            return 0;
        };
        let mut total = 0i32;
        for t in 0..handler.tanks() {
            let f = handler.fluid_in_tank(t);
            if !f.is_empty() && self.matches_fluid(&f) {
                total = total.saturating_add(f.amount);
            }
        }
        total
    }

    fn matches_fluid(&self, fluid: &fluids::FluidStack) -> bool {
        let fstack = self.filtering.filter();
        if fstack.is_empty() {
            return true;
        }
        fluids::fluid_from_item(&fstack).is_some_and(|(expected, _)| expected.same_fluid(fluid))
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for SmartObserverBlockEntity {
    fn resource_location(&self) -> &'static str {
        CONTENT_OBSERVER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let block = Block::from_state_id(state);
        if block.name != CONTENT_OBSERVER {
            return;
        }
        let hit_zero = {
            let mut ticks = self
                .turn_off_ticks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *ticks > 0 {
                *ticks -= 1;
                *ticks == 0
            } else {
                false
            }
        };
        if hit_zero {
            world.schedule_block_tick(block, self.position, 1, TickPriority::Normal);
        }

        let dir = target_direction(state);
        let target_pos = self.position.offset(dir.to_offset());

        // 1. Block match when filter is set.
        if !self.filtering.filter().is_empty() {
            let target_block = world.get_block(&target_pos);
            if let Some(item) = pumpkin_data::item::Item::from_id(target_block.item_id) {
                let stack = ItemStack::new(1, item);
                if self.filtering.test(&stack) {
                    self.activate(world, 3);
                    return;
                }
            }
        }

        // 2. Belt transported item at segment center.
        if let Some(belt_be) = belt::belt_at(world, &target_pos)
            && let Some(belt_ref) = belt::as_belt(&belt_be)
            && belt_ref
                .has_matching_item_near_segment(world, &target_pos, |s| self.filtering.test(s))
        {
            self.activate(world, 6);
            return;
        }

        // 3. Chain conveyor looping packages.
        if let Some(conv) = chain_conveyor::conveyor_at(world, &target_pos)
            && conv.has_matching_package(|s| self.filtering.test(s))
        {
            self.activate(world, 6);
            return;
        }

        // 4. Item inventory (bypass sidedness).
        if let Some(handler) = inventory::handler_at(world, &target_pos) {
            let found = inventory::extract(
                handler.as_ref(),
                |s| self.filtering.test(s),
                ExtractionCountMode::UpTo,
                1,
                true,
            );
            if !found.is_empty() {
                self.activate(world, 6);
                return;
            }
        }

        // 5. Fluid handler (bypass sidedness).
        if let Some(fhandler) = fluids::fluid_handler_at(world, &target_pos, None) {
            for t in 0..fhandler.tanks() {
                let f = fhandler.fluid_in_tank(t);
                if !f.is_empty() && self.matches_fluid(&f) {
                    self.activate(world, 6);
                    return;
                }
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int(
            "TurnOff",
            *self
                .turn_off_ticks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        self.filtering.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn observer_at(world: &World, pos: &BlockPos) -> Option<Arc<SmartObserverBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// `SmartObserverBlock.onFunnelTransfer`: wakes adjacent observers facing `funnel_pos`.
pub fn on_funnel_transfer(world: &Arc<World>, funnel_pos: &BlockPos, stack: &ItemStack) {
    for dir in BlockDirection::all() {
        let obs_pos = funnel_pos.offset(dir.to_offset());
        let state = world.get_block_state_id(&obs_pos);
        if Block::from_state_id(state).name != CONTENT_OBSERVER {
            continue;
        }
        if target_direction(state) != dir.opposite() {
            continue;
        }
        if let Some(obs) = observer_at(world, &obs_pos)
            && obs.filtering.test(stack)
        {
            obs.activate(world, 4);
        }
    }
}

/// Create's `SmartObserverBlock` (`create:content_observer`).
pub struct SmartObserverBlock;

impl BlockMetadata for SmartObserverBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CONTENT_OBSERVER])
    }
}

impl BlockBehaviour for SmartObserverBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let look = args.player.get_entity().get_facing().to_block_direction();
        let horiz = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let mut chosen = if args.player.get_entity().is_sneaking() {
            look
        } else {
            look.opposite()
        };
        for dir in BlockDirection::all() {
            let adj = args.position.offset(dir.to_offset());
            if has_observable_target(args.world, &adj, dir.opposite()) {
                chosen = dir;
                break;
            }
        }
        let base = set_props(
            args.block,
            args.block.default_state.id,
            &[("powered", "false")],
        );
        directed_state_from_dir(args.block, base, chosen, horiz)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SmartObserverBlockEntity::new(*args.position)));
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if flag(state, "powered") {
            let next = set_props(args.block, state, &[("powered", "false")]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            args.world.update_neighbors(args.position, None);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(obs) = observer_at(args.world, args.position)
        {
            let f = obs.filtering.filter();
            if filter::is_filter_item(&f) {
                args.world.drop_stack_at(
                    args.position.to_centered_f64(),
                    pumpkin_util::math::vector3::Vector3::default(),
                    f,
                );
            }
        }
    }

    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        flag(args.state.id, "powered")
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if !flag(args.state.id, "powered") {
            return 0;
        }
        if args.direction == target_direction(args.state.id).opposite() {
            0
        } else {
            15
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if !args.player.get_entity().is_sneaking()
            && let Some(obs) = observer_at(args.world, args.position)
            && filter::is_filter_item(args.item_stack)
        {
            let changed = obs.filtering.on_short_interact(
                args.world,
                args.position,
                args.player,
                pumpkin_util::Hand::Right,
            );
            if changed {
                obs.sync(args.world);
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(obs) = observer_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if obs
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            obs.sync(args.world);
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}

// ---------------------------------------------------------------------------
// Threshold Switch (`create:stockpile_switch`)
// ---------------------------------------------------------------------------

struct ThresholdData {
    on_above: i32,
    off_below: i32,
    inverted: bool,
    in_stacks: bool,
    current_level: i32,
    current_min: i32,
    current_max: i32,
    redstone_state: bool,
    powered_after_delay: bool,
    lazy_tick: i32,
}

impl Default for ThresholdData {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl ThresholdData {
    const DEFAULT: Self = Self {
        on_above: 128,
        off_below: 64,
        inverted: false,
        in_stacks: false,
        current_level: -1,
        current_min: 0,
        current_max: 0,
        redstone_state: false,
        powered_after_delay: false,
        lazy_tick: 0,
    };
}

/// Create's `ThresholdSwitchBlockEntity` (`create:stockpile_switch`).
pub struct ThresholdSwitchBlockEntity {
    position: BlockPos,
    data: Mutex<ThresholdData>,
    filtering: FilteringBehaviour,
}

impl ThresholdSwitchBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(ThresholdData::default()),
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.on_above = read_float_or_int(nbt, "OnAboveAmount", 128);
        d.off_below = read_float_or_int(nbt, "OffBelowAmount", 64);
        d.inverted = nbt.get_bool("Inverted").unwrap_or(false);
        d.in_stacks = nbt.get_bool("InStacks").unwrap_or(false);
        d.current_level = nbt.get_int("CurrentAmount").unwrap_or(-1);
        d.current_min = nbt.get_int("CurrentMinAmount").unwrap_or(0);
        d.current_max = nbt.get_int("CurrentMaxAmount").unwrap_or(0);
        d.redstone_state = nbt.get_bool("Powered").unwrap_or(false);
        d.powered_after_delay = nbt.get_bool("PoweredAfterDelay").unwrap_or(false);
        drop(d);
        be.filtering.read_nbt(nbt);
        be
    }

    #[must_use]
    pub fn is_powered(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .powered_after_delay
    }

    /// Returns `(current, min, max)` when attached to a compatible storage (for `DisplayLink` `fill_level`).
    #[must_use]
    pub fn fill_level(&self) -> Option<(i32, i32, i32)> {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (d.current_level >= 0 && d.current_max > d.current_min).then_some((
            d.current_level,
            d.current_min,
            d.current_max,
        ))
    }

    /// Configures thresholds from `ConfigureThresholdSwitchPacket`.
    pub fn configure(
        &self,
        world: &Arc<World>,
        off_below: i32,
        on_above: i32,
        invert: bool,
        in_stacks: bool,
    ) {
        let invert_changed = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            d.off_below = off_below.max(0);
            d.on_above = on_above.max(0);
            let ch = d.inverted != invert;
            d.inverted = invert;
            d.in_stacks = in_stacks;
            ch
        };
        self.update_current_level(world);
        if invert_changed {
            self.update_power_after_delay(world);
        }
        self.sync(world);
    }

    /// Polls target storage, updates hysteresis state & visual `level` (`0..5`).
    #[expect(clippy::too_many_lines)]
    pub fn update_current_level(&self, world: &Arc<World>) {
        let (block, state) = world.get_block_and_state(&self.position);
        if block.name != STOCKPILE_SWITCH {
            return;
        }
        let dir = target_direction(state.id);
        let target_pos = self.position.offset(dir.to_offset());

        // A `ThresholdSwitchObservable` in front, Simulated's rope winch,
        // comes before any storage.
        let stored: Option<(i32, i32, i32)> = inventory::handler_at(world, &target_pos)
            .map(|handler| {
                let mut cur = 0i32;
                let mut max = 0i32;
                for slot in 0..handler.slots() {
                    let s = handler.stack_in_slot(slot);
                    let limit = i32::from(handler.slot_limit(slot).min(64));
                    if s.is_empty() {
                        max = max.saturating_add(limit);
                    } else {
                        max = max.saturating_add(i32::from(s.get_max_stack_size()).min(limit));
                        if self.filtering.test(&s) {
                            cur = cur.saturating_add(i32::from(s.item_count));
                        }
                    }
                }
                (cur, 0, max)
            })
            .or_else(|| {
                let fhandler = fluids::fluid_handler_at(world, &target_pos, None)?;
                let fstack = self.filtering.filter();
                let wanted = (!fstack.is_empty())
                    .then(|| fluids::fluid_from_item(&fstack))
                    .flatten();
                let mut cur = 0i32;
                let mut max = 0i32;
                for t in 0..fhandler.tanks() {
                    max = max.saturating_add(fhandler.tank_capacity(t));
                    let f = fhandler.fluid_in_tank(t);
                    if !f.is_empty()
                        && wanted
                            .as_ref()
                            .is_none_or(|(expected, _)| expected.same_fluid(&f))
                    {
                        cur = cur.saturating_add(f.amount);
                    }
                }
                Some((cur, 0, max))
            });
        let measured = crate::mods::simulated::rope::threshold_level(world, &target_pos).or(stored);

        let (visual_level, schedule_power, changed) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = (d.current_level, d.redstone_state);
            if let Some((raw_cur, min, max)) = measured {
                let cur = raw_cur.clamp(min, max.max(min));
                d.current_min = min;
                d.current_max = max;
                d.current_level = cur;
                let mult = if d.in_stacks { 64 } else { 1 };
                let off_thresh = d.off_below.saturating_mul(mult);
                let on_thresh = d.on_above.saturating_mul(mult);
                if d.redstone_state && cur <= off_thresh {
                    d.redstone_state = false;
                } else if !d.redstone_state && cur >= on_thresh {
                    d.redstone_state = true;
                }
                let lvl = if cur <= 0 || max <= min {
                    0
                } else {
                    let norm = (cur - min) as f32 / (max - min) as f32;
                    (1.0 + norm * 4.0).floor().clamp(1.0, 5.0) as i32
                };
                (
                    lvl,
                    prev.1 != d.redstone_state,
                    prev.0 != d.current_level || prev.1 != d.redstone_state,
                )
            } else {
                d.current_min = -1;
                d.current_max = -1;
                d.current_level = -1;
                let was = d.redstone_state;
                d.redstone_state = false;
                (0, was, prev.0 != -1 || was)
            }
        };

        let level_str = match visual_level {
            1 => "1",
            2 => "2",
            3 => "3",
            4 => "4",
            5 => "5",
            _ => "0",
        };
        if mods::state_prop(state.id, "level") != Some(level_str) {
            let next = set_props(block, state.id, &[("level", level_str)]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }
        if schedule_power {
            world.schedule_block_tick(block, self.position, 2, TickPriority::Normal);
        }
        if changed {
            self.sync(world);
        }
    }

    fn update_power_after_delay(&self, world: &Arc<World>) {
        let changed = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next = d.inverted != d.redstone_state;
            let ch = d.powered_after_delay != next;
            d.powered_after_delay = next;
            ch
        };
        if changed {
            world.update_neighbors(&self.position, None);
            self.sync(world);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

fn read_float_or_int(nbt: &NbtCompound, key: &str, default: i32) -> i32 {
    if let Some(v) = nbt.get_int(key) {
        return v;
    }
    if let Some(v) = nbt.get_float(key) {
        return v as i32;
    }
    default
}

impl BlockEntity for ThresholdSwitchBlockEntity {
    fn resource_location(&self) -> &'static str {
        STOCKPILE_SWITCH
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let should_poll = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            d.lazy_tick += 1;
            if d.lazy_tick >= 10 {
                d.lazy_tick = 0;
                true
            } else {
                false
            }
        };
        if should_poll {
            self.update_current_level(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Create 6.0.10 writes OnAboveAmount/OffBelowAmount as TAG_Float.
        nbt.put_float("OnAboveAmount", d.on_above as f32);
        nbt.put_float("OffBelowAmount", d.off_below as f32);
        nbt.put_bool("Inverted", d.inverted);
        nbt.put_int("CurrentAmount", d.current_level);
        nbt.put_int("CurrentMinAmount", d.current_min);
        nbt.put_int("CurrentMaxAmount", d.current_max);
        nbt.put_bool("InStacks", d.in_stacks);
        nbt.put_bool("Powered", d.redstone_state);
        nbt.put_bool("PoweredAfterDelay", d.powered_after_delay);
        drop(d);
        self.filtering.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn switch_at(world: &World, pos: &BlockPos) -> Option<Arc<ThresholdSwitchBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// C2S `create:configure_stockswitch` (`ConfigureThresholdSwitchPacket`).
pub fn handle_configure_stockswitch(player: &Player, mut data: &[u8]) {
    if matches!(
        player.gamemode.load(),
        pumpkin_util::GameMode::Spectator | pumpkin_util::GameMode::Adventure
    ) {
        return;
    }
    let Ok(pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(off_below) = data.get_i32_be() else {
        return;
    };
    let Ok(on_above) = data.get_i32_be() else {
        return;
    };
    let Ok(invert) = data.get_bool() else {
        return;
    };
    let Ok(in_stacks) = data.get_bool() else {
        return;
    };
    if player
        .get_entity()
        .pos
        .load()
        .squared_distance_to_vec(&pos.to_centered_f64())
        > 400.0
    {
        return;
    }
    let world = player.world();
    if let Some(sw) = switch_at(&world, &pos) {
        sw.configure(&world, off_below, on_above, invert, in_stacks);
    }
}

/// Create's `ThresholdSwitchBlock` (`create:stockpile_switch`).
pub struct ThresholdSwitchBlock;

impl BlockMetadata for ThresholdSwitchBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STOCKPILE_SWITCH])
    }
}

impl BlockBehaviour for ThresholdSwitchBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let look = args.player.get_entity().get_facing().to_block_direction();
        let horiz = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let mut chosen = look;
        for dir in BlockDirection::all() {
            let adj = args.position.offset(dir.to_offset());
            if inventory::has_handler_at(args.world, &adj)
                || fluids::has_fluid_handler_at(args.world, &adj, dir.opposite())
            {
                chosen = dir;
                break;
            }
        }
        let base = set_props(args.block, args.block.default_state.id, &[("level", "0")]);
        directed_state_from_dir(args.block, base, chosen, horiz)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(ThresholdSwitchBlockEntity::new(*args.position)));
        }
        if let Some(sw) = switch_at(args.world, args.position) {
            sw.update_current_level(args.world);
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        if let Some(sw) = switch_at(args.world, args.position) {
            sw.update_power_after_delay(args.world);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(sw) = switch_at(args.world, args.position)
        {
            let f = sw.filtering.filter();
            if filter::is_filter_item(&f) {
                args.world.drop_stack_at(
                    args.position.to_centered_f64(),
                    pumpkin_util::math::vector3::Vector3::default(),
                    f,
                );
            }
        }
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if args.direction == target_direction(args.state.id).opposite() {
            return 0;
        }
        if switch_at(args.world, args.position).is_some_and(|sw| sw.is_powered()) {
            15
        } else {
            0
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if !args.player.get_entity().is_sneaking()
            && let Some(sw) = switch_at(args.world, args.position)
            && filter::is_filter_item(args.item_stack)
        {
            let changed = sw.filtering.on_short_interact(
                args.world,
                args.position,
                args.player,
                pumpkin_util::Hand::Right,
            );
            if changed {
                sw.update_current_level(args.world);
                sw.sync(args.world);
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(sw) = switch_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if sw
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            sw.update_current_level(args.world);
            sw.sync(args.world);
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}

/// Registers the observer blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(SmartObserverBlock);
    blocks.register(ThresholdSwitchBlock);
}

/// Factory helpers for `create:content_observer` and `create:stockpile_switch`.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        CONTENT_OBSERVER => Some(Arc::new(SmartObserverBlockEntity::new(position))),
        STOCKPILE_SWITCH => Some(Arc::new(ThresholdSwitchBlockEntity::new(position))),
        _ => None,
    }
}

#[must_use]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        CONTENT_OBSERVER => Some(Arc::new(SmartObserverBlockEntity::read(nbt, position))),
        STOCKPILE_SWITCH => Some(Arc::new(ThresholdSwitchBlockEntity::read(nbt, position))),
        _ => None,
    }
}
