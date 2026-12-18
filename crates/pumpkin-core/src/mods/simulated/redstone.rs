//! Simulated's redstone inductor and accumulator, two diodes with a signal
//! that moves one step at a time.
//!
//! The inductor's output walks to the signal behind it, a step every so many
//! ticks; the accumulator's climbs while a signal is behind it and falls
//! while one is beside it, a step every so many ticks. Either inverts on a
//! click.
//! Ported from `S:content.blocks.redstone.{redstone_inductor,
//! redstone_accumulator}` (Create: Aeronautics' Simulated, MIT licensed) on
//! vanilla's `AbstractDiodeBlock`. `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::get_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, EmitsRedstonePowerArgs, GetRedstonePowerArgs,
    GetStateForNeighborUpdateArgs, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnScheduledTickArgs, OnShortInteractArgs, OnStateReplacedArgs, PlacedArgs, PlayerPlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, facing_of, flag, set_flag, set_props};
use crate::mods::create::redstone::{
    check_tick_on_neighbor, diode_neighbor_changed, diode_on_place, diode_set_placed_by,
    diode_state_replaced, diode_survives, follow_input, input_signal, output_towards,
    update_target,
};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::world::World;

/// The inductor's block entity type, as the clients name it.
pub const INDUCTOR: &str = "simulated:redstone_inductor";
/// The accumulator's block entity type, as the clients name it.
pub const ACCUMULATOR: &str = "simulated:redstone_accumulator";

/// `RedstoneInductorValueBehaviour.between(0, 60 * 20 * 60)`, and its
/// `value`.
const INDUCTOR_DELAY_MAX: i32 = 60 * 20 * 60;
const DEFAULT_DELAY: i32 = 10;
/// `RedstoneAccumulatorBlockEntity`: `between(2, 60 * 20 * 60)`, and Create's
/// `BrassDiodeScrollValueBehaviour.setValue`, which floors at 2.
const ACCUMULATOR_DELAY_MIN: i32 = 2;

fn inverted(state: BlockStateId) -> bool {
    flag(state, "inverted")
}

/// What either diode remembers: the signal it gives, how far it has counted
/// towards the next step, and how many ticks a step takes.
struct DiodeData {
    output_signal: i32,
    delay_ticks: i32,
    /// `ScrollValue`.
    input_delay: i32,
}

impl DiodeData {
    const fn new() -> Self {
        Self {
            output_signal: 0,
            delay_ticks: 0,
            input_delay: DEFAULT_DELAY,
        }
    }
}

/// The output the diode gives, as `getOutputSignal` has it: inverted by
/// `INVERTED`.
fn output_of(output_signal: i32, state: BlockStateId) -> u8 {
    let signal = if inverted(state) {
        15 - output_signal
    } else {
        output_signal
    };
    signal.clamp(0, 15) as u8
}

/// `Level.getSignal(pos, dir)` on the block at `pos`.
fn signal_at(world: &World, pos: &BlockPos, direction: BlockDirection) -> u8 {
    let (block, state) = world.get_block_and_state(pos);
    get_redstone_power(block, state, world, pos, direction)
}

/// The block entity behind a diode, by its block entity.
fn diode_at(world: &World, position: &BlockPos) -> Option<Arc<SimulatedDiodeBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

// ---------------------------------------------------------------------------
// Inductor
// ---------------------------------------------------------------------------

/// Simulated's `RedstoneInductorBlock`, an `AbstractDiodeBlock` whose output
/// follows the signal behind it one step at a time.
pub struct RedstoneInductorBlock;

impl BlockMetadata for RedstoneInductorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:redstone_inductor"])
    }
}

impl BlockBehaviour for RedstoneInductorBlock {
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

    /// `DiodeBlock.neighborChanged`: the `POWERED` flag follows the signal
    /// behind the diode, as any diode's does.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        diode_neighbor_changed(&args, |world, pos, block, state| {
            check_tick_on_neighbor(world, pos, block, state, 0);
        });
    }

    /// `DiodeBlock.tick`, at `getDelay` 0.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        follow_input(&args, 0);
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        // `DiodeBlock.updateShape`: off a floor it goes.
        if args.direction == BlockDirection::Down
            && !args
                .world
                .get_block_state(args.neighbor_position)
                .is_side_solid(BlockDirection::Up)
        {
            return Block::AIR.default_state.id;
        }
        args.state_id
    }

    /// `DiodeBlock.onRemove`.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        diode_state_replaced(&args);
    }

    /// `useItemOn`: `toggle`, which a wrench, a sneaking player or one who
    /// may not build passes on.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        toggle(args.world, args.position, args.player)
    }

    /// A click with nothing in hand toggles too.
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        toggle(args.world, args.position, args.player)
    }

    /// `RedstoneInductorValueBehaviour.onShortInteract`: a tap on the value
    /// box is a click.
    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        if wrench::is_wrench(&held) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        toggle(args.world, args.position, args.player)
    }

    /// `RedstoneInductorValueBehaviour.setValueSettings`: ticks, seconds or
    /// minutes by the row; row 0 allows 0.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(diode) = diode_at(args.world, args.position) else {
            return;
        };
        let multiplier = match args.settings.row {
            0 => 1,
            1 => 20,
            _ => 60 * 20,
        };
        let floor = i32::from(args.settings.row != 0);
        let value = floor.max(floor.max(args.settings.value) * multiplier);
        let changed = diode.lock().input_delay != value;
        diode.lock().input_delay = value.clamp(0, INDUCTOR_DELAY_MAX);
        if changed {
            feedback_sound(args.world, args.position);
            diode.sync(args.world);
        }
    }

    /// `canConnectRedstone`: along the diode's own line only.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        facing_of(args.state.id).is_some_and(|facing| facing.to_axis() == args.direction.to_axis())
    }

    /// `getSignal`: `FACING == side`, so the block in front of the diode takes the
    /// output, as a repeater's does.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let output = diode_at(args.world, args.position).map_or(0, |diode| {
            output_of(diode.lock().output_signal, args.state.id)
        });
        output_towards(&args, output)
    }

    /// `DiodeBlock.getDirectSignal`.
    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        self.get_weak_redstone_power(args)
    }
}

/// `toggle`: the diode inverts, and what it faces hears of it.
fn toggle(world: &Arc<World>, position: &BlockPos, player: &Player) -> BlockActionResult {
    if !player.may_build() || player.get_entity().is_sneaking() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let state = world.get_block_state_id(position);
    let was_inverted = inverted(state);
    if let Some(next) = set_flag(
        Block::from_state_id(state),
        state,
        "inverted",
        !was_inverted,
    ) {
        world.set_block_state(position, next, BlockFlags::NOTIFY_ALL);
    }
    if let Some(diode) = diode_at(world, position) {
        diode.update_signal(world, position);
    }
    world.play_sound_fine(
        Sound::BlockLeverClick,
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        0.3,
        if was_inverted { 0.5 } else { 0.6 },
    );
    BlockActionResult::SuccessServer
}

// ---------------------------------------------------------------------------
// Accumulator
// ---------------------------------------------------------------------------

/// Simulated's `RedstoneAccumulatorBlock`, an `AbstractDiodeBlock` whose
/// output climbs on a signal behind it and falls on one beside it.
pub struct RedstoneAccumulatorBlock;

impl BlockMetadata for RedstoneAccumulatorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:redstone_accumulator"])
    }
}

impl BlockBehaviour for RedstoneAccumulatorBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        diode_on_place(&args)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        diode_survives(args.block_accessor, args.position)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        update_target(args.world, args.position, args.state_id, args.block);
    }

    /// `checkTickOnNeighbor`: with every neighbour change the flags follow
    /// the signals around the diode.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        diode_neighbor_changed(&args, |world, pos, block, state| {
            let next = updated_state(world, pos, state);
            world.set_block_state(pos, next, BlockFlags::NOTIFY_LISTENERS);
            update_target(world, pos, next, block);
        });
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.direction == BlockDirection::Down
            && !args
                .world
                .get_block_state(args.neighbor_position)
                .is_side_solid(BlockDirection::Up)
        {
            return Block::AIR.default_state.id;
        }
        args.state_id
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        diode_state_replaced(&args);
    }

    /// `useItemOn`: the diode inverts, and its flags follow at once.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        invert(args.world, args.position)
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        invert(args.world, args.position)
    }

    /// `BrassDiodeScrollValueBehaviour.setValueSettings`: ticks, seconds or
    /// minutes by the row, at least 2.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(diode) = diode_at(args.world, args.position) else {
            return;
        };
        let multiplier = match args.settings.row {
            0 => 1,
            1 => 20,
            _ => 60 * 20,
        };
        let value = ACCUMULATOR_DELAY_MIN.max(args.settings.value.max(1) * multiplier);
        let changed = diode.lock().input_delay != value;
        diode.lock().input_delay = value.clamp(ACCUMULATOR_DELAY_MIN, INDUCTOR_DELAY_MAX);
        if changed {
            feedback_sound(args.world, args.position);
            diode.sync(args.world);
        }
    }

    /// `canConnectRedstone`: any side.
    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    /// `getSignal`: `FACING == side`, so the block in front of the diode takes the
    /// output, as a repeater's does.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let output = diode_at(args.world, args.position).map_or(0, |diode| {
            output_of(diode.lock().output_signal, args.state.id)
        });
        output_towards(&args, output)
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        self.get_weak_redstone_power(args)
    }
}

/// `Direction.getCounterClockWise` about Y: three quarter turns the other
/// way.
const fn counter_clockwise(direction: BlockDirection) -> BlockDirection {
    let axis = pumpkin_data::block_properties::Axis::Y;
    direction
        .clockwise_around(axis)
        .clockwise_around(axis)
        .clockwise_around(axis)
}

/// `getUpdatedBlockstate`: `POWERED` by a signal behind the diode,
/// `SIDE_POWERED` by one beside it, `POWERING` by its own output.
fn updated_state(world: &World, position: &BlockPos, state: BlockStateId) -> BlockStateId {
    let block = Block::from_state_id(state);
    let Some(facing) = facing_of(state) else {
        return state;
    };
    let back = facing.opposite();
    let left = position.offset(counter_clockwise(back).to_offset());
    let right = position.offset(
        back.clockwise_around(pumpkin_data::block_properties::Axis::Y)
            .to_offset(),
    );
    let left_signal = signal_at(
        world,
        &left,
        back.clockwise_around(pumpkin_data::block_properties::Axis::Y)
            .opposite(),
    ) > 0;
    let right_signal = signal_at(world, &right, counter_clockwise(back).opposite()) > 0;
    let behind = position.offset(facing.to_offset());
    let back_signal = signal_at(world, &behind, facing) > 0;
    let front_signal = diode_at(world, position)
        .is_some_and(|diode| output_of(diode.lock().output_signal, state) > 0);
    set_props(
        block,
        state,
        &[
            ("side_powered", bool_str(left_signal || right_signal)),
            ("powered", bool_str(back_signal)),
            ("powering", bool_str(front_signal)),
        ],
    )
}

/// `useItemOn`: the diode inverts, its neighbours hear of it, and the click
/// sounds by the way it was.
fn invert(world: &Arc<World>, position: &BlockPos) -> BlockActionResult {
    let state = world.get_block_state_id(position);
    let was_inverted = inverted(state);
    let Some(flipped) = set_flag(
        Block::from_state_id(state),
        state,
        "inverted",
        !was_inverted,
    ) else {
        return BlockActionResult::SuccessServer;
    };
    let next = updated_state(world, position, flipped);
    world.set_block_state(position, next, BlockFlags::NOTIFY_LISTENERS);
    world.update_neighbors(position, None);
    world.play_sound_fine(
        Sound::BlockLeverClick,
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        0.3,
        if was_inverted { 0.5 } else { 0.6 },
    );
    BlockActionResult::SuccessServer
}

// ---------------------------------------------------------------------------
// The block entity
// ---------------------------------------------------------------------------

/// Simulated's `RedstoneInductorBlockEntity` and
/// `RedstoneAccumulatorBlockEntity`, which keep the same three numbers.
pub struct SimulatedDiodeBlockEntity {
    kind: &'static str,
    position: BlockPos,
    data: Mutex<DiodeData>,
}

impl SimulatedDiodeBlockEntity {
    /// A fresh one of `kind` at `position`, as placing one leaves it.
    #[must_use]
    pub const fn new(kind: &'static str, position: BlockPos) -> Self {
        Self {
            kind,
            position,
            data: Mutex::new(DiodeData::new()),
        }
    }

    pub(in crate::mods::simulated) fn read(
        kind: &'static str,
        nbt: &NbtCompound,
        position: BlockPos,
    ) -> Self {
        let diode = Self::new(kind, position);
        let mut data = diode.lock();
        data.output_signal = nbt.get_int("OutputSignal").unwrap_or(0);
        data.delay_ticks = nbt.get_int("DelayTicks").unwrap_or(0);
        data.input_delay = nbt.get_int("ScrollValue").unwrap_or(DEFAULT_DELAY);
        drop(data);
        diode
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DiodeData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `sendData`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `RedstoneInductorBlockEntity.updateSignal`: `updateFacingBlock`, the
    /// diode's own neighbours and the block in front of it.
    fn update_signal(&self, world: &Arc<World>, position: &BlockPos) {
        world.update_neighbors(position, None);
        if let Some(facing) = facing_of(world.get_block_state_id(position)) {
            let front = position.offset(facing.opposite().to_offset());
            world.update_neighbors(&front, None);
        }
        self.sync(world);
    }

    /// `RedstoneInductorBlockEntity.tick`: the output walks to the signal
    /// behind the diode, one step every `inputDelay` ticks; at 0 it follows
    /// at once.
    fn tick_inductor(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let back_signal = i32::from(input_signal(world, &self.position, state));
        let powered = flag(state, "powered");
        let mut data = self.lock();
        let mut next = data.output_signal;
        if next == 0 && !powered {
            data.delay_ticks = 0;
        }
        if data.input_delay != 0 && data.delay_ticks >= data.input_delay {
            data.delay_ticks = 0;
            if next > back_signal {
                next -= 1;
            }
            if next < back_signal {
                next += 1;
            }
        } else if data.input_delay == 0 && data.delay_ticks > 2 {
            data.delay_ticks = 0;
            next = back_signal;
        }
        data.delay_ticks += 1;
        if data.output_signal != next {
            data.output_signal = next;
            drop(data);
            self.update_signal(world, &self.position);
        }
    }

    /// `RedstoneAccumulatorBlockEntity.tick`: the output climbs while the
    /// `POWERED` flag stands and falls while `SIDE_POWERED` does, a step
    /// every `inputDelay` ticks; while it counts, the block in front hears.
    fn tick_accumulator(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = facing_of(state) else {
            return;
        };
        let back_signal = flag(state, "powered");
        let side_signal = flag(state, "side_powered");
        if back_signal && side_signal {
            return;
        }
        let mut data = self.lock();
        if !back_signal && !side_signal {
            data.delay_ticks = 0;
        }
        let mut next = data.output_signal;
        let step = data.delay_ticks == data.input_delay;
        let mut changed = false;
        if step {
            if back_signal {
                next += 1;
                data.delay_ticks = 0;
            } else if side_signal {
                next -= 1;
                data.delay_ticks = 0;
            }
            changed = next != data.output_signal;
            if changed {
                data.output_signal = next.clamp(0, 15);
            }
        } else {
            data.delay_ticks = (data.delay_ticks + 1).min(data.input_delay);
        }
        drop(data);
        if changed {
            Self::set_output_update(world, &self.position, state);
        } else if !step {
            world.update_neighbors(&self.position, None);
            world.update_neighbors(&self.position.offset(facing.to_offset()), None);
        }
    }

    /// `setOutputSignal`'s `updateFacingBlock`: the diode's own neighbours
    /// and the block behind it.
    fn set_output_update(world: &Arc<World>, position: &BlockPos, state: BlockStateId) {
        world.update_neighbors(position, None);
        if let Some(facing) = facing_of(state) {
            let back = position.offset(facing.opposite().to_offset());
            world.update_neighbors(&back, None);
        }
    }
}

impl BlockEntity for SimulatedDiodeBlockEntity {
    /// `tick`: the inductor walks to the signal behind it; the accumulator
    /// counts a signal behind it up and one beside it down.
    fn tick(&self, world: &Arc<World>) {
        match self.kind {
            INDUCTOR => self.tick_inductor(world),
            ACCUMULATOR => self.tick_accumulator(world),
            _ => {}
        }
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_int("ScrollValue", data.input_delay);
        nbt.put_int("OutputSignal", data.output_signal);
        nbt.put_int("DelayTicks", data.delay_ticks);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(INDUCTOR, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        self.kind
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `sendData`: the client draws the diode by its output.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
