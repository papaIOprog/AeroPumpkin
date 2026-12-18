//! Create's standalone redstone: the analog lever, the rose quartz lamp and
//! the brass diodes (`com.simibubi.create.content.redstone`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use pumpkin_data::FacingExt;
use pumpkin_data::block_properties::{Axis, RedstoneWireLikeProperties};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::{BlockAccessor, BlockFlags};
use rustc_hash::FxHashSet;

use super::decoration::{
    bool_str, connected_direction, direction_name, facing_of, flag, set_flag, set_props,
};
use super::{value_settings, wrench};
use crate::block::blocks::redstone::{block_receives_redstone_power, get_redstone_power};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockIsReplacing, BlockMetadata, CanPlaceAtArgs, EmitsRedstonePowerArgs,
    GetRedstonePowerArgs, GetStateForNeighborUpdateArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, OnScheduledTickArgs, OnShortInteractArgs, OnStateReplacedArgs, PlacedArgs,
    PlayerPlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::world::World;

pub const ANALOG_LEVER: &str = "create:analog_lever";
pub const ROSE_QUARTZ_LAMP: &str = "create:rose_quartz_lamp";
pub const PULSE_REPEATER: &str = "create:pulse_repeater";
pub const PULSE_EXTENDER: &str = "create:pulse_extender";
pub const PULSE_TIMER: &str = "create:pulse_timer";
pub const POWERED_LATCH: &str = "create:powered_latch";
pub const POWERED_TOGGLE_LATCH: &str = "create:powered_toggle_latch";

/// `AnalogLeverBlockEntity`: the ticks the output waits after a change.
const CHANGE_DELAY: i32 = 15;
/// `RoseQuartzLampBlock.forEachInCluster`: how far from the lamp a change
/// started on the lamps of its cluster may be.
const CLUSTER_RANGE: i32 = 16;
/// `BrassDiodeScrollValueBehaviour.between`.
const MAX_STATE_MIN: i32 = 2;
const MAX_STATE_MAX: i32 = 72000;
/// `BrassDiodeBlock.getDelay`.
const BRASS_DIODE_DELAY: u8 = 2;
/// `ToggleLatchBlock.getDelay`.
const LATCH_DELAY: u8 = 1;

/// The modded state's `facing`, as a direction.
#[must_use]
pub fn facing(state: BlockStateId) -> Option<BlockDirection> {
    facing_of(state)
}

/// Whether `block` is one of Create's or Simulated's diodes, which vanilla's `DiodeBlock`
/// counts among its own for locking and priority.
#[must_use]
pub fn is_diode(block: &Block) -> bool {
    matches!(
        block.name,
        PULSE_REPEATER
            | PULSE_EXTENDER
            | PULSE_TIMER
            | POWERED_LATCH
            | POWERED_TOGGLE_LATCH
            | "simulated:redstone_inductor"
            | "simulated:redstone_accumulator"
    )
}

// ---------------------------------------------------------------------------
// Analog lever (`AnalogLeverBlock`, `AnalogLeverBlockEntity`).
// ---------------------------------------------------------------------------

/// Create's `AnalogLeverBlockEntity`: the lever's strength, 0 to 15, which
/// its neighbours hear again `CHANGE_DELAY` ticks after the last change.
pub struct AnalogLeverBlockEntity {
    position: BlockPos,
    state: Mutex<i32>,
    change_timer: Mutex<i32>,
}

impl AnalogLeverBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(0),
            change_timer: Mutex::new(0),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let lever = Self::new(position);
        *lever
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt.get_int("State").unwrap_or(0);
        *lever
            .change_timer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("ChangeTimer").unwrap_or(0);
        lever
    }

    fn state(&self) -> i32 {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `changeState`: one step up, or down when `back`; the strength the
    /// lever shows afterwards.
    fn change_state(&self, back: bool) -> i32 {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = *state;
        *state = (*state + if back { -1 } else { 1 }).clamp(0, 15);
        if previous != *state {
            *self
                .change_timer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = CHANGE_DELAY;
        }
        *state
    }

    /// `sendData`: the client's lever follows the strength.
    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

/// `AnalogLeverBlock.updateNeighbors`: the lever's neighbours, and those of
/// the block it is attached to.
fn update_lever_neighbours(world: &Arc<World>, pos: &BlockPos, state: BlockStateId) {
    world.update_neighbors(pos, None);
    if let Some(connected) = connected_direction(state) {
        world.update_neighbors(&pos.offset(connected.opposite().to_offset()), None);
    }
}

impl BlockEntity for AnalogLeverBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        let mut timer = self
            .change_timer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *timer <= 0 {
            return;
        }
        *timer -= 1;
        if *timer > 0 {
            return;
        }
        drop(timer);
        update_lever_neighbours(
            world,
            &self.position,
            world.get_block_state_id(&self.position),
        );
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("State", self.state());
        nbt.put_int(
            "ChangeTimer",
            *self
                .change_timer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ANALOG_LEVER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn with_lever<R>(
    world: &World,
    pos: &BlockPos,
    action: impl FnOnce(&AnalogLeverBlockEntity) -> R,
) -> Option<R> {
    let entity = world.get_block_entity(pos)?;
    let lever = entity.as_any().downcast_ref::<AnalogLeverBlockEntity>()?;
    Some(action(lever))
}

/// `FaceAttachedHorizontalDirectionalBlock.canAttach`: the block at the end
/// of `connected` has a sturdy face towards the lever.
fn can_attach(world: &dyn BlockAccessor, pos: &BlockPos, connected: BlockDirection) -> bool {
    let support = pos.offset(connected.opposite().to_offset());
    world.get_block_state(&support).is_side_solid(connected)
}

/// Create's `AnalogLeverBlock`: a lever whose strength runs from 0 to 15.
pub struct AnalogLeverBlock;

impl BlockMetadata for AnalogLeverBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ANALOG_LEVER])
    }
}

impl BlockBehaviour for AnalogLeverBlock {
    /// `FaceAttachedHorizontalDirectionalBlock.getStateForPlacement`: the
    /// first of the nearest looking directions the lever can hang on; a
    /// vertical one makes it floor or ceiling, the rest wall mounted.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        // `args.direction` is the clicked face reversed.
        let clicked_face = args.direction.opposite();
        let mut directions = args
            .player
            .get_entity()
            .get_entity_facing_order()
            .map(|facing| facing.to_block_direction());
        if matches!(args.replacing, BlockIsReplacing::None) {
            // `getNearestLookingDirections` puts the clicked face first.
            let into = clicked_face.opposite();
            if let Some(at) = directions.iter().position(|direction| *direction == into) {
                directions.copy_within(0..at, 1);
                directions[0] = into;
            }
        }
        let horizontal = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let mut last = args.block.default_state.id;
        for direction in directions {
            let (face, facing) = if direction.to_axis() == Axis::Y {
                (
                    if direction == BlockDirection::Up {
                        "ceiling"
                    } else {
                        "floor"
                    },
                    horizontal,
                )
            } else {
                ("wall", direction.opposite())
            };
            last = set_props(
                args.block,
                args.block.default_state.id,
                &[("face", face), ("facing", direction_name(facing))],
            );
            if let Some(connected) = connected_direction(last)
                && can_attach(args.world, args.position, connected)
            {
                return last;
            }
        }
        // Nothing to hang on: the last candidate, which `can_place_at` turns
        // down, as vanilla's `null` does.
        last
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        connected_direction(args.state.id)
            .is_some_and(|connected| can_attach(args.block_accessor, args.position, connected))
    }

    /// `updateShape`: the lever goes with the block it hangs on.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        match connected_direction(args.state_id) {
            Some(connected)
                if connected.opposite() == args.direction
                    && !can_attach(args.world, args.position, connected) =>
            {
                Block::AIR.default_state.id
            }
            _ => args.state_id,
        }
    }

    /// `useWithoutItem`: a click turns the lever up, sneaking down.
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let sneaking = args.player.get_entity().is_sneaking();
        with_lever(args.world, args.position, |lever| {
            let state = lever.change_state(sneaking);
            let pitch = 0.25 + (state + 5) as f32 / 15.0 * 0.5;
            args.world.play_sound_fine(
                Sound::BlockLeverClick,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                0.2,
                pitch,
            );
            lever.tell(args.world);
        })
        .map_or(BlockActionResult::PassToDefaultBlockAction, |()| {
            BlockActionResult::Success
        })
    }

    /// `onRemove`: a lever that was on tells its neighbours; its strength
    /// went with its block entity, so they re-read whatever it was.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if !args.moved {
            update_lever_neighbours(args.world, args.position, args.old_state_id);
        }
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        with_lever(args.world, args.position, AnalogLeverBlockEntity::state).unwrap_or(0) as u8
    }

    /// `getDirectSignal`: strongly into the block it is attached to.
    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if connected_direction(args.state.id) == Some(args.direction) {
            self.get_weak_redstone_power(args)
        } else {
            0
        }
    }
}

// ---------------------------------------------------------------------------
// Rose quartz lamp (`RoseQuartzLampBlock`).
// ---------------------------------------------------------------------------

/// `RoseQuartzLampBlock.forEachInCluster`: the lamps connected to the one at
/// `start`, within `CLUSTER_RANGE` of it.
fn cluster(world: &Arc<World>, start: &BlockPos, block: &Block) -> Vec<BlockPos> {
    let mut frontier = VecDeque::from([*start]);
    let mut visited = FxHashSet::from_iter([*start]);
    let mut lamps = Vec::new();
    while let Some(pos) = frontier.pop_front() {
        for side in BlockDirection::all() {
            let next = pos.offset(side.to_offset());
            let offset = next.0 - start.0;
            if offset.x.abs() + offset.y.abs() + offset.z.abs() > CLUSTER_RANGE
                || !visited.insert(next)
            {
                continue;
            }
            if world.get_block(&next) == block {
                lamps.push(next);
                frontier.push_back(next);
            }
        }
    }
    lamps
}

/// `RoseQuartzLampBlock.scheduleActivation`.
fn schedule_activation(world: &Arc<World>, pos: &BlockPos, block: &Block) {
    if !world.is_block_tick_scheduled(pos, block) {
        world.schedule_block_tick(block, *pos, 1, TickPriority::Normal);
    }
}

/// `RoseQuartzLampBlock.getDistanceToPowered`: down the column of lamps away
/// from a comparator, the signal of the first one that is lit.
fn distance_to_powered(world: &World, pos: &BlockPos, column: BlockDirection, block: &Block) -> u8 {
    let mut current = *pos;
    for power in (1..=15u8).rev() {
        let (current_block, state) = world.get_block_and_state(&current);
        if current_block != block {
            return 0;
        }
        if flag(state.id, "powering") {
            return power;
        }
        current = current.offset(column.to_offset());
    }
    0
}

/// Create's `RoseQuartzLampBlock`: of a cluster of lamps, the one powered
/// last gives the signal, and keeps giving it until another is powered.
pub struct RoseQuartzLampBlock;

impl BlockMetadata for RoseQuartzLampBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ROSE_QUARTZ_LAMP])
    }
}

impl BlockBehaviour for RoseQuartzLampBlock {
    /// `getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let powered = block_receives_redstone_power(args.world, args.position);
        set_props(
            args.block,
            args.block.default_state.id,
            &[("powered", bool_str(powered))],
        )
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = flag(state, "powered");
        if powered == block_receives_redstone_power(args.world, args.position) {
            return;
        }
        if powered {
            if let Some(off) = set_flag(args.block, state, "powered", false) {
                args.world
                    .set_block_state(args.position, off, BlockFlags::NOTIFY_LISTENERS);
            }
            return;
        }
        // Every other lamp of the cluster goes dark and is told so; this one
        // lights up and takes the cluster's signal over.
        for lamp in cluster(args.world, args.position, args.block) {
            if let Some(off) = set_flag(
                args.block,
                args.world.get_block_state_id(&lamp),
                "powering",
                false,
            ) {
                args.world
                    .set_block_state(&lamp, off, BlockFlags::NOTIFY_LISTENERS);
            }
            schedule_activation(args.world, &lamp, args.block);
        }
        let on = set_props(
            args.block,
            state,
            &[
                ("powered", "true"),
                ("powering", "true"),
                ("activate", "true"),
            ],
        );
        args.world
            .set_block_state(args.position, on, BlockFlags::NOTIFY_LISTENERS);
        args.world.update_neighbors(args.position, None);
        schedule_activation(args.world, args.position, args.block);
    }

    /// `tick`: the lamp keeps the signal its activation gave it.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let should_power = flag(state, "activate");
        if flag(state, "powering") || should_power {
            let next = set_props(
                args.block,
                state,
                &[("activate", "false"), ("powering", bool_str(should_power))],
            );
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        }
        args.world.update_neighbors(args.position, None);
    }

    /// `onWrenched`: the wrench flips the lamp's signal and tells its cluster.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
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
        let state = args.world.get_block_state_id(args.position);
        let Some(next) = set_flag(args.block, state, "powering", !flag(state, "powering")) else {
            return BlockActionResult::Pass;
        };
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        wrench::rotate_sound(args.world, args.position);
        for lamp in cluster(args.world, args.position, args.block) {
            args.world.update_neighbors(&lamp, None);
        }
        BlockActionResult::SuccessServer
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    /// `getSignal`: nothing to another lamp, the distance to the lit lamp to
    /// a comparator, and the signal to everyone else.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let to = args.position.offset(args.direction.opposite().to_offset());
        let (to_block, _) = args.world.get_block_and_state(&to);
        if to_block == args.block {
            return 0;
        }
        if to_block == &Block::COMPARATOR {
            return distance_to_powered(args.world, args.position, args.direction, args.block);
        }
        signal(flag(args.state.id, "powering"))
    }

    // No `getDirectSignal`: a lamp gives no strong signal, so it does not
    // power the block it sits on.

    /// `shouldCheckWeakPower`: a lamp does not pass the signal behind it on.
    fn should_check_weak_power(&self, _state: &BlockState) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Diodes (`DiodeBlock`, `BrassDiodeBlock`, `ToggleLatchBlock`,
// `PoweredLatchBlock`).
// ---------------------------------------------------------------------------

/// `DiodeBlock.getStateForPlacement`: the input is on the side the player
/// stands on.
pub(in crate::mods) fn diode_on_place(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let facing = args
        .player
        .get_entity()
        .get_horizontal_facing()
        .opposite()
        .to_block_direction();
    set_props(
        args.block,
        args.block.default_state.id,
        &[("facing", direction_name(facing))],
    )
}

/// `DiodeBlock.canSurvive`: on a block with a sturdy top.
pub(in crate::mods) fn diode_survives(world: &dyn BlockAccessor, pos: &BlockPos) -> bool {
    world
        .get_block_state(&pos.down())
        .is_side_solid(BlockDirection::Up)
}

/// `DiodeBlock.getInputSignal`: the signal behind the diode.
pub(in crate::mods) fn input_signal(world: &World, pos: &BlockPos, state: BlockStateId) -> u8 {
    let Some(facing) = facing_of(state) else {
        return 0;
    };
    let source = pos.offset(facing.to_offset());
    let (block, source_state) = world.get_block_and_state(&source);
    let power = get_redstone_power(block, source_state, world, &source, facing);
    if power >= 15 {
        return power;
    }
    power.max(if block == &Block::REDSTONE_WIRE {
        RedstoneWireLikeProperties::from_state_id(source_state.id).power
    } else {
        0
    })
}

/// `DiodeBlock.shouldPrioritize`: a diode behind this one that does not face
/// it is about to change, so this one goes first.
fn prioritizes(world: &World, pos: &BlockPos, state: BlockStateId) -> bool {
    let Some(behind) = facing_of(state).map(|facing| facing.opposite()) else {
        return false;
    };
    let (block, block_state) = world.get_block_and_state(&pos.offset(behind.to_offset()));
    crate::block::blocks::redstone::is_diode(block) && facing_of(block_state.id) != Some(behind)
}

/// `DiodeBlock.updateNeighborsInFront`: the block the diode gives its output
/// to, and that block's other neighbours.
pub(in crate::mods) fn update_target(
    world: &Arc<World>,
    pos: &BlockPos,
    state: BlockStateId,
    block: &Block,
) {
    let Some(facing) = facing_of(state) else {
        return;
    };
    let front = pos.offset(facing.opposite().to_offset());
    world.update_neighbor(&front, block);
    world.update_neighbors(&front, Some(facing));
}

/// `DiodeBlock.tick`'s `setBlock(pos, state, 2)`, with the `onPlace` vanilla
/// runs after any change of a block's state: the block in front is told.
fn set_diode_state(world: &Arc<World>, pos: &BlockPos, block: &Block, next: BlockStateId) {
    world.set_block_state(pos, next, BlockFlags::NOTIFY_LISTENERS);
    update_target(world, pos, next, block);
}

/// `DiodeBlock.setPlacedBy`: a diode placed into a signal turns on.
pub(in crate::mods) fn diode_set_placed_by(args: &PlayerPlacedArgs<'_>) {
    if input_signal(args.world, args.position, args.state_id) > 0 {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }
}

/// `DiodeBlock.onRemove`.
pub(in crate::mods) fn diode_state_replaced(args: &OnStateReplacedArgs<'_>) {
    if !args.moved && Block::from_state_id(args.old_state_id) != args.block {
        update_target(args.world, args.position, args.old_state_id, args.block);
    }
}

/// `DiodeBlock.neighborChanged`: a diode that lost its floor drops; one whose
/// input changed follows it after its delay.
pub(in crate::mods) fn diode_neighbor_changed(
    args: &OnNeighborUpdateArgs<'_>,
    check: impl FnOnce(&Arc<World>, &BlockPos, &Block, BlockStateId),
) {
    // Shape updates may already have popped this cell.
    if args.world.get_block(args.position) != args.block {
        return;
    }
    let state = args.world.get_block_state_id(args.position);
    if !diode_survives(args.world.as_ref(), args.position) {
        args.world
            .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
        return;
    }
    check(args.world, args.position, args.block, state);
}

/// `DiodeBlock.checkTickOnNeighbor`.
pub(in crate::mods) fn check_tick_on_neighbor(
    world: &Arc<World>,
    pos: &BlockPos,
    block: &Block,
    state: BlockStateId,
    delay: u8,
) {
    let powered = flag(state, "powered");
    let should = input_signal(world, pos, state) > 0;
    if powered == should || world.is_block_tick_scheduled(pos, block) {
        return;
    }
    let priority = if prioritizes(world, pos, state) {
        TickPriority::ExtremelyHigh
    } else if powered {
        TickPriority::VeryHigh
    } else {
        TickPriority::High
    };
    world.schedule_block_tick(block, *pos, delay, priority);
}

/// `DiodeBlock.tick`: the diode follows its input; one that turns on after
/// its pulse ended turns off again `delay` ticks later.
pub(in crate::mods) fn follow_input(args: &OnScheduledTickArgs<'_>, delay: u8) {
    let (block, state) = args.world.get_block_and_state(args.position);
    let powered = flag(state.id, "powered");
    let should = input_signal(args.world, args.position, state.id) > 0;
    if powered && !should {
        if let Some(off) = set_flag(block, state.id, "powered", false) {
            set_diode_state(args.world, args.position, block, off);
        }
    } else if !powered && let Some(on) = set_flag(block, state.id, "powered", true) {
        set_diode_state(args.world, args.position, block, on);
        if !should {
            args.world
                .schedule_block_tick(block, *args.position, delay, TickPriority::VeryHigh);
        }
    }
}

/// A redstone signal that is all or nothing.
const fn signal(on: bool) -> u8 {
    if on { 15 } else { 0 }
}

/// A diode's `getSignal`: the output when the reader is on the output side,
/// opposite `facing`, and nothing anywhere else.
pub(in crate::mods) fn output_towards(args: &GetRedstonePowerArgs<'_>, output: u8) -> u8 {
    if facing_of(args.state.id) == Some(args.direction) {
        output
    } else {
        0
    }
}

/// The pulse a brass diode paces, as its block entity type's `PULSE`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pulse {
    Repeater,
    Extender,
    Timer,
}

impl Pulse {
    const REPEATER: u8 = Self::Repeater as u8;
    const EXTENDER: u8 = Self::Extender as u8;
    const TIMER: u8 = Self::Timer as u8;

    const fn of(pulse: u8) -> Self {
        match pulse {
            Self::EXTENDER => Self::Extender,
            Self::TIMER => Self::Timer,
            _ => Self::Repeater,
        }
    }

    /// `BrassDiodeBlockEntity.defaultValue`: the pulse timer starts at a
    /// second, the others at two ticks.
    const fn default_max_state(self) -> i32 {
        match self {
            Self::Timer => 20,
            _ => MAX_STATE_MIN,
        }
    }
}

/// Create's `BrassDiodeBlockEntity`: a counter up to the `maxState` the value
/// box sets, which paces the diode's pulse.
pub struct BrassDiodeBlockEntity<const PULSE: u8> {
    position: BlockPos,
    state: Mutex<i32>,
    max_state: Mutex<i32>,
}

impl<const PULSE: u8> BrassDiodeBlockEntity<PULSE> {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(0),
            max_state: Mutex::new(Pulse::of(PULSE).default_max_state()),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let diode = Self::new(position);
        *diode
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt.get_int("State").unwrap_or(0);
        let default = *diode
            .max_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *diode
            .max_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("ScrollValue").unwrap_or(default);
        diode
    }

    /// `BrassDiodeScrollValueBehaviour.getValueSettings`: the value as its
    /// board shows it, in ticks, seconds or minutes.
    fn value_settings(&self) -> (i32, i32) {
        let value = *self
            .max_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if value > 1200 {
            (2, value / 1200)
        } else if value > 60 {
            (1, value / 20)
        } else {
            (0, value)
        }
    }

    /// `ScrollValueBehaviour.setValue`, with `onMaxDelayChanged`: the counter
    /// stays within the new top, and the client's copy is told.
    fn set_max_state(self: &Arc<Self>, world: &Arc<World>, value: i32) {
        let value = value.clamp(MAX_STATE_MIN, MAX_STATE_MAX);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut max = self
            .max_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *max == value {
            return;
        }
        *max = value;
        *state = (*state).clamp(0, value);
        drop((state, max));
        let entity: Arc<dyn BlockEntity> = self.clone();
        world.update_block_entity(&entity);
    }

    /// `updateState`: the `powering` the diode's block is set to, if any.
    fn update_state(&self, powered: bool, powering: bool) -> Option<bool> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let max = *self
            .max_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at_min = *state <= 0;
        let mut set = None;
        match Pulse::of(PULSE) {
            Pulse::Repeater => {
                if !at_min || powered {
                    if *state > max + 1 {
                        if !powered && !powering {
                            *state = 0;
                        }
                    } else {
                        *state += 1;
                        if *state == max - 1 && !powering {
                            set = Some(true);
                        } else if *state == max + 1 && powering {
                            set = Some(false);
                        }
                    }
                }
            }
            Pulse::Extender => {
                if !at_min || powered {
                    if at_min || powered {
                        set = Some(true);
                        *state = max;
                    } else if *state == 1 {
                        if powering {
                            set = Some(false);
                        }
                        if !powered {
                            *state = 0;
                        }
                    } else if !powered {
                        *state -= 1;
                    }
                }
            }
            Pulse::Timer => {
                if !powered && *state < max - 1 {
                    *state += 1;
                } else {
                    *state = 0;
                }
                let should = !powered
                    && if max == MAX_STATE_MIN {
                        *state == 0
                    } else {
                        *state <= 1
                    };
                if powering != should {
                    set = Some(should);
                }
            }
        }
        set
    }
}

impl<const PULSE: u8> BlockEntity for BrassDiodeBlockEntity<PULSE> {
    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(next) = self.update_state(flag(state, "powered"), flag(state, "powering")) else {
            return;
        };
        let block = Block::from_state_id(state);
        if let Some(changed) = set_flag(block, state, "powering", next) {
            // `setBlockAndUpdate`.
            world.set_block_state(&self.position, changed, BlockFlags::NOTIFY_ALL);
            update_target(world, &self.position, changed, block);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int(
            "State",
            *self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        nbt.put_int(
            "ScrollValue",
            *self
                .max_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        match Pulse::of(PULSE) {
            Pulse::Repeater => PULSE_REPEATER,
            Pulse::Extender => PULSE_EXTENDER,
            Pulse::Timer => PULSE_TIMER,
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// `BrassDiodeBlock.toggle`: a click turns the diode's signal around, unless
/// the player sneaks or holds the wrench, which turns the diode instead.
fn brass_diode_toggle(
    world: &Arc<World>,
    pos: &BlockPos,
    player: &Arc<Player>,
    held: &ItemStack,
) -> BlockActionResult {
    if !player.may_build() || player.get_entity().is_sneaking() || wrench::is_wrench(held) {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let (block, state) = world.get_block_and_state(pos);
    world.play_sound_fine(
        Sound::BlockLeverClick,
        SoundCategory::Blocks,
        &pos.to_centered_f64(),
        0.3,
        if flag(state.id, "inverted") { 0.5 } else { 0.6 },
    );
    if let Some(next) = set_flag(block, state.id, "inverted", !flag(state.id, "inverted")) {
        world.set_block_state(pos, next, BlockFlags::NOTIFY_ALL);
        update_target(world, pos, next, block);
    }
    BlockActionResult::Success
}

/// Create's `BrassDiodeBlock`: a diode whose output follows a counter the
/// value box paces; `PULSE` is which of the three it is.
pub struct BrassDiodeBlock<const PULSE: u8>;

impl BlockMetadata for BrassDiodeBlock<{ Pulse::REPEATER }> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PULSE_REPEATER])
    }
}

impl BlockMetadata for BrassDiodeBlock<{ Pulse::EXTENDER }> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PULSE_EXTENDER])
    }
}

impl BlockMetadata for BrassDiodeBlock<{ Pulse::TIMER }> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PULSE_TIMER])
    }
}

impl<const PULSE: u8> BlockBehaviour for BrassDiodeBlock<PULSE> {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        diode_on_place(&args)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        diode_survives(args.block_accessor, args.position)
    }

    /// `DiodeBlock.onPlace`.
    fn placed(&self, args: PlacedArgs<'_>) {
        update_target(args.world, args.position, args.state_id, args.block);
    }

    /// `DiodeBlock.setPlacedBy`.
    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        diode_set_placed_by(&args);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        diode_neighbor_changed(&args, |world, pos, block, state| {
            check_tick_on_neighbor(world, pos, block, state, BRASS_DIODE_DELAY);
        });
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        follow_input(&args, BRASS_DIODE_DELAY);
    }

    /// `DiodeBlock.onRemove`.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        diode_state_replaced(&args);
    }

    /// `useItemOn`: `toggle`.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        brass_diode_toggle(args.world, args.position, args.player, args.item_stack)
    }

    /// `BrassDiodeScrollValueBehaviour.onShortInteract`: a tap on the value
    /// box is a click.
    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        brass_diode_toggle(args.world, args.position, args.player, &held)
    }

    /// `BrassDiodeScrollValueBehaviour.setValueSettings`: the board's rows
    /// are ticks, seconds and minutes.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Ok(diode) = Arc::downcast::<BrassDiodeBlockEntity<PULSE>>(entity) else {
            return;
        };
        let multiplier = match args.settings.row {
            0 => 1,
            1 => 20,
            _ => 1200,
        };
        if (args.settings.row, args.settings.value) != diode.value_settings() {
            value_settings::feedback_sound(args.world, args.position);
        }
        diode.set_max_state(
            args.world,
            MAX_STATE_MIN.max(args.settings.value.max(1) * multiplier),
        );
    }

    /// `canConnectRedstone`: along the diode's own line only.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        facing_of(args.state.id).is_some_and(|facing| facing.to_axis() == args.direction.to_axis())
    }

    /// `getSignal`: `POWERING ^ INVERTED` on the output side.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let output = flag(args.state.id, "powering") ^ flag(args.state.id, "inverted");
        output_towards(&args, signal(output))
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        self.get_weak_redstone_power(args)
    }
}

/// `ToggleLatchBlock.activated`: a click flips the latch's signal.
fn latch_activated(
    world: &Arc<World>,
    pos: &BlockPos,
    block: &Block,
    state: BlockStateId,
) -> BlockActionResult {
    world.play_sound_fine(
        Sound::BlockLeverClick,
        SoundCategory::Blocks,
        &pos.to_centered_f64(),
        0.3,
        if flag(state, "powering") { 0.5 } else { 0.6 },
    );
    if let Some(next) = set_flag(block, state, "powering", !flag(state, "powering")) {
        set_diode_state(world, pos, block, next);
    }
    BlockActionResult::Success
}

/// Create's `ToggleLatchBlock`: a diode whose output flips each time its
/// input turns on, and on a click.
pub struct ToggleLatchBlock;

impl BlockMetadata for ToggleLatchBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[POWERED_TOGGLE_LATCH])
    }
}

impl BlockBehaviour for ToggleLatchBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        diode_on_place(&args)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        diode_survives(args.block_accessor, args.position)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        update_target(args.world, args.position, args.state_id, args.block);
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        diode_set_placed_by(&args);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        diode_neighbor_changed(&args, |world, pos, block, state| {
            check_tick_on_neighbor(world, pos, block, state, LATCH_DELAY);
        });
    }

    /// `ToggleLatchBlock.tick`: the latch follows its input like any diode,
    /// and its output flips as the input turns on.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let before = args.world.get_block_state_id(args.position);
        follow_input(&args, LATCH_DELAY);
        let after = args.world.get_block_state_id(args.position);
        if !flag(before, "powered")
            && flag(after, "powered")
            && let Some(next) = set_flag(args.block, after, "powering", !flag(after, "powering"))
        {
            set_diode_state(args.world, args.position, args.block, next);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        diode_state_replaced(&args);
    }

    /// `useItemOn`: the wrench turns the latch, a click flips its signal.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if !args.player.may_build() || args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        latch_activated(
            args.world,
            args.position,
            args.block,
            args.world.get_block_state_id(args.position),
        )
    }

    /// `canConnectRedstone`: along the latch's own line only.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        facing_of(args.state.id).is_some_and(|facing| facing.to_axis() == args.direction.to_axis())
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        output_towards(&args, signal(flag(args.state.id, "powering")))
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        self.get_weak_redstone_power(args)
    }
}

/// `PoweredLatchBlock.isPoweredOnSides`: a signal or lit dust beside the
/// latch, either side of its line.
fn powered_on_sides(world: &World, pos: &BlockPos, state: BlockStateId) -> bool {
    let Some(facing) = facing_of(state) else {
        return false;
    };
    [facing.rotate_clockwise(), facing.rotate_counter_clockwise()]
        .into_iter()
        .any(|side| {
            let at = pos.offset(side.to_offset());
            let (block, block_state) = world.get_block_and_state(&at);
            get_redstone_power(block, block_state, world, &at, side) > 0
                || (block == &Block::REDSTONE_WIRE
                    && RedstoneWireLikeProperties::from_state_id(block_state.id).power > 0)
        })
}

/// `PoweredLatchBlock.checkTickOnNeighbor`: the latch follows its back input
/// and its side input.
fn powered_latch_check(world: &Arc<World>, pos: &BlockPos, block: &Block, state: BlockStateId) {
    let back = flag(state, "powered");
    let should_back = input_signal(world, pos, state) > 0;
    let side = flag(state, "powered_side");
    let should_side = powered_on_sides(world, pos, state);
    if world.is_block_tick_scheduled(pos, block) || (back == should_back && side == should_side) {
        return;
    }
    let priority = if prioritizes(world, pos, state) {
        TickPriority::ExtremelyHigh
    } else if side || back {
        TickPriority::VeryHigh
    } else {
        TickPriority::High
    };
    world.schedule_block_tick(block, *pos, LATCH_DELAY, priority);
}

/// Create's `PoweredLatchBlock`: a latch that follows its back input and
/// each side input, its output being the one that was powered last.
pub struct PoweredLatchBlock;

impl BlockMetadata for PoweredLatchBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[POWERED_LATCH])
    }
}

impl BlockBehaviour for PoweredLatchBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        diode_on_place(&args)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        diode_survives(args.block_accessor, args.position)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        update_target(args.world, args.position, args.state_id, args.block);
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        diode_set_placed_by(&args);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        diode_neighbor_changed(&args, powered_latch_check);
    }

    /// `PoweredLatchBlock.tick`.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let (block, state) = args.world.get_block_and_state(args.position);
        let back = flag(state.id, "powered");
        let should_back = input_signal(args.world, args.position, state.id) > 0;
        let side = flag(state.id, "powered_side");
        let should_side = powered_on_sides(args.world, args.position, state.id);
        let mut next = state.id;
        if back != should_back {
            next = set_props(block, next, &[("powered", bool_str(should_back))]);
            if should_back {
                next = set_props(block, next, &[("powering", "true")]);
            } else if side {
                next = set_props(block, next, &[("powering", "false")]);
            }
        }
        if side != should_side {
            next = set_props(block, next, &[("powered_side", bool_str(should_side))]);
            if should_side {
                next = set_props(block, next, &[("powering", "false")]);
            } else if back {
                next = set_props(block, next, &[("powering", "true")]);
            }
        }
        if next != state.id {
            set_diode_state(args.world, args.position, block, next);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        diode_state_replaced(&args);
    }

    /// `useItemOn`: the wrench turns the latch; a click flips its signal
    /// while one input backs it, and does nothing otherwise.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if !args.player.may_build() || args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let state = args.world.get_block_state_id(args.position);
        if flag(state, "powered") != flag(state, "powered_side") {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        latch_activated(args.world, args.position, args.block, state)
    }

    /// `canConnectRedstone`: on any horizontal side.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        args.direction.is_horizontal()
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        output_towards(&args, signal(flag(args.state.id, "powering")))
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        self.get_weak_redstone_power(args)
    }
}

// ---------------------------------------------------------------------------
// Registration & block entity factories.
// ---------------------------------------------------------------------------

/// Registers Create's standalone redstone blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(AnalogLeverBlock);
    blocks.register(RoseQuartzLampBlock);
    blocks.register(BrassDiodeBlock::<{ Pulse::REPEATER }>);
    blocks.register(BrassDiodeBlock::<{ Pulse::EXTENDER }>);
    blocks.register(BrassDiodeBlock::<{ Pulse::TIMER }>);
    blocks.register(ToggleLatchBlock);
    blocks.register(PoweredLatchBlock);
}

pub(crate) fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        ANALOG_LEVER => Some(Arc::new(AnalogLeverBlockEntity::new(position))),
        PULSE_REPEATER => Some(Arc::new(BrassDiodeBlockEntity::<{ Pulse::REPEATER }>::new(
            position,
        ))),
        PULSE_EXTENDER => Some(Arc::new(BrassDiodeBlockEntity::<{ Pulse::EXTENDER }>::new(
            position,
        ))),
        PULSE_TIMER => Some(Arc::new(BrassDiodeBlockEntity::<{ Pulse::TIMER }>::new(
            position,
        ))),
        _ => None,
    }
}

pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        ANALOG_LEVER => Some(Arc::new(AnalogLeverBlockEntity::read(nbt, position))),
        PULSE_REPEATER => Some(Arc::new(
            BrassDiodeBlockEntity::<{ Pulse::REPEATER }>::read(nbt, position),
        )),
        PULSE_EXTENDER => Some(Arc::new(
            BrassDiodeBlockEntity::<{ Pulse::EXTENDER }>::read(nbt, position),
        )),
        PULSE_TIMER => Some(Arc::new(BrassDiodeBlockEntity::<{ Pulse::TIMER }>::read(
            nbt, position,
        ))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpoison<T>(
        value: std::sync::LockResult<std::sync::MutexGuard<'_, T>>,
    ) -> std::sync::MutexGuard<'_, T> {
        value.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `AnalogLeverBlockEntity.changeState`: a step each way, held at 0 and
    /// 15, with the output's delay armed only by a real change.
    #[test]
    fn an_analog_lever_steps_through_its_strength() {
        let lever = AnalogLeverBlockEntity::new(BlockPos::new(0, 0, 0));
        assert_eq!(lever.change_state(false), 1);
        assert_eq!(*unpoison(lever.change_timer.lock()), CHANGE_DELAY);
        for _ in 0..20 {
            lever.change_state(false);
        }
        assert_eq!(lever.state(), 15);
        *unpoison(lever.change_timer.lock()) = 0;
        assert_eq!(lever.change_state(false), 15);
        assert_eq!(*unpoison(lever.change_timer.lock()), 0);
        for _ in 0..20 {
            lever.change_state(true);
        }
        assert_eq!(lever.state(), 0);
    }

    /// `PulseRepeaterBlockEntity.updateState`: on `maxState - 1` ticks after
    /// the input, off two ticks later, then back to rest.
    #[test]
    fn pulse_repeater_pulses_once_its_counter_reaches_the_delay() {
        let diode = BrassDiodeBlockEntity::<{ Pulse::REPEATER }>::new(BlockPos::new(0, 0, 0));
        let mut powering = false;
        let mut seen = Vec::new();
        for tick in 0..7 {
            let set = diode.update_state(tick < 4, powering);
            if let Some(next) = set {
                powering = next;
            }
            seen.push(set);
        }
        assert_eq!(
            seen,
            [Some(true), None, Some(false), None, None, None, None]
        );
        assert_eq!(*unpoison(diode.state.lock()), 0);
    }

    /// `PulseExtenderBlockEntity.updateState`: on for as long as the input
    /// is, then `maxState` ticks more.
    #[test]
    fn pulse_extender_holds_the_pulse_for_its_top() {
        let diode = BrassDiodeBlockEntity::<{ Pulse::EXTENDER }>::new(BlockPos::new(0, 0, 0));
        assert_eq!(diode.update_state(true, false), Some(true));
        assert_eq!(diode.update_state(false, true), None);
        assert_eq!(diode.update_state(false, true), Some(false));
        assert_eq!(diode.update_state(false, false), None);
    }

    /// `PulseTimerBlockEntity.updateState`: a pulse of two ticks every
    /// `maxState` ticks without input, nothing while the input is on.
    #[test]
    fn pulse_timer_pulses_on_its_own() {
        let diode = BrassDiodeBlockEntity::<{ Pulse::TIMER }>::new(BlockPos::new(0, 0, 0));
        let mut powering = false;
        let mut seen = Vec::new();
        for _ in 0..22 {
            let set = diode.update_state(false, powering);
            if let Some(next) = set {
                powering = next;
            }
            seen.push(set);
        }
        assert_eq!(seen[..5], [Some(true), Some(false), None, None, None]);
        assert_eq!(seen[19], Some(true));
        assert_eq!(seen[20..], [None, Some(false)]);
        assert_eq!(diode.update_state(true, false), None);
    }

    /// `BrassDiodeScrollValueBehaviour.getValueSettings`: ticks up to a
    /// minute, seconds up to twenty minutes, minutes past that.
    #[test]
    fn a_diode_value_reads_as_its_board_rows() {
        let diode = BrassDiodeBlockEntity::<{ Pulse::EXTENDER }>::new(BlockPos::new(0, 0, 0));
        let rows = |value| {
            *unpoison(diode.max_state.lock()) = value;
            diode.value_settings()
        };
        assert_eq!(rows(2), (0, 2));
        assert_eq!(rows(60), (0, 60));
        assert_eq!(rows(61), (1, 3));
        assert_eq!(rows(1200), (1, 60));
        assert_eq!(rows(1201), (2, 1));
    }
}
