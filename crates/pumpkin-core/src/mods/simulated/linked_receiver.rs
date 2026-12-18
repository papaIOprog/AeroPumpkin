//! Simulated's linked receivers: two blocks that take a Create redstone link
//! network's signal by where the transmitters stand.
//!
//! The directional one gives the more the closer a transmitter is to the way
//! it faces; the modulating one by a transmitter's distance, between a
//! minimum and a maximum it is set to. Both give their signal to the block
//! they are attached to, strongly, and weakly all round.
//! Ported from `S:content.blocks.redstone.{AbstractLinkedReceiverBlockEntity,
//! directional_receiver, modulating_receiver}` (Create: Aeronautics'
//! Simulated, MIT licensed) on Create's `LinkBehaviour`. `S:` is
//! `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, EmitsRedstonePowerArgs, GetRedstonePowerArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, UseWithItemArgs,
};
use crate::entity::player::Player;
use crate::mods::create::decoration::{facing_of, flag, set_flag, set_props};
use crate::mods::create::redstone_link::{self, FrequencyPair, LINK_RANGE_SQ};
use crate::mods::create::wrench;
use crate::mods::packets::read_block_pos;
use crate::world::World;

/// The directional receiver's block entity type, as the clients name it.
pub const DIRECTIONAL: &str = "simulated:directional_linked_receiver";
/// The modulating receiver's block entity type, as the clients name it.
pub const MODULATING: &str = "simulated:modulating_linked_receiver";

/// `ConfigureModulatingLinkedRecieverPacket`
/// (`simulated:configure_modulating_linked_reciever`): the receiver, then its
/// minimum and its maximum range.
pub const CONFIGURE: &str = "simulated:configure_modulating_linked_reciever";

/// `ModulatingLinkedReceiverBlockEntity.RANGE_LIMIT`: further than any
/// transmitter counts.
const RANGE_LIMIT: f64 = 256.0;

/// `SimBlockEntityConfigurationPacket.maxRangeSqr`.
const CONFIGURE_RANGE_SQUARED: f64 = 20.0;

/// `AllItems.LINKED_TYPEWRITER`: the typewriter in hand keeps the modulating
/// receiver's screen to itself.
const LINKED_TYPEWRITER: &str = "simulated:linked_typewriter";

/// Which of the two receivers a block entity is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Directional,
    Modulating,
}

impl Kind {
    fn of(name: &str) -> Self {
        if name == MODULATING {
            Self::Modulating
        } else {
            Self::Directional
        }
    }
}

/// What a receiver remembers: its two frequencies, the signal it received
/// and how it was found, and, for the modulating one, its ranges.
struct ReceiverData {
    first: ItemStack,
    last: ItemStack,
    registered: Option<FrequencyPair>,
    received_signal: i32,
    raw_signal_value: f64,
    received_changed: bool,
    min_range: i32,
    max_range: i32,
    distance_to_closest: f64,
    old_distance_to_closest: f64,
    angle_to_closest: f64,
}

impl Default for ReceiverData {
    fn default() -> Self {
        Self {
            first: ItemStack::EMPTY.clone(),
            last: ItemStack::EMPTY.clone(),
            registered: None,
            received_signal: 0,
            raw_signal_value: 0.0,
            received_changed: false,
            min_range: 8,
            max_range: 64,
            distance_to_closest: 0.0,
            old_distance_to_closest: 0.0,
            angle_to_closest: 0.0,
        }
    }
}

/// The receiver at `position`.
pub(crate) fn receiver_at(
    world: &World,
    position: &BlockPos,
) -> Option<Arc<LinkedReceiverBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// Where a block stands in the world, as Sable shows it.
fn shown(world: &Arc<World>, position: &BlockPos) -> Vector3<f64> {
    world.shown_position(position)
}
/// Whether the block a receiver is attached to still holds it.
fn attached(
    world: &dyn pumpkin_world::world::BlockAccessor,
    position: &BlockPos,
    state: BlockStateId,
) -> bool {
    facing_of(state).is_some_and(|facing| {
        !world
            .get_block_state(&position.offset(facing.opposite().to_offset()))
            .replaceable()
    })
}

/// `LinkHandler.onBlockInteract`: an item in hand on one of the receiver's
/// two frequency slots sets that slot to the item.
fn set_frequency(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if args.item_stack.is_empty() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let Some(receiver) = receiver_at(args.world, args.position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let state = args.world.get_block_state_id(args.position);
    let facing = facing_of(state).unwrap_or(BlockDirection::Up);
    let local = args.hit.cursor_pos;
    let first = match facing {
        BlockDirection::Up | BlockDirection::Down => f64::from(local.z) >= 0.5,
        _ => f64::from(local.y) >= 0.5,
    };
    receiver.set_frequency(args.world, first, args.item_stack);
    args.world.play_sound_fine(
        Sound::EntityItemFrameAddItem,
        SoundCategory::Blocks,
        &args.position.to_centered_f64(),
        0.25,
        0.1,
    );

    BlockActionResult::SuccessServer
}

/// The two receivers' shared block behaviour: a `WrenchableDirectionalBlock`
/// that stands on the block it faces away from.
macro_rules! receiver_block {
    ($block:ident, $name:expr, $kind:expr) => {
        pub struct $block;

        impl BlockMetadata for $block {
            fn ids() -> Box<[BlockId]> {
                crate::mods::ported_blocks("simulated", &[$name])
            }
        }

        impl BlockBehaviour for $block {
            /// `getStateForPlacement`: facing the face clicked.
            fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
                set_props(
                    args.block,
                    args.block.default_state.id,
                    &[(
                        "facing",
                        crate::mods::create::decoration::direction_name(args.direction.opposite()),
                    )],
                )
            }

            /// `canSurvive`: on a block that does not give way.
            fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
                attached(args.block_accessor, args.position, args.state.id)
            }

            fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
                let state = args.world.get_block_state_id(args.position);
                if !attached(args.world.as_ref(), args.position, state) {
                    args.world
                        .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
                }
            }

            /// `useItemOn`: the wrench turns it, the typewriter passes, the
            /// modulating receiver opens its screen, and an item sets a
            /// frequency slot.
            fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
                if wrench::is_wrench(args.item_stack) {
                    return wrench::use_on(&args);
                }
                if crate::mods::is_item(args.item_stack, LINKED_TYPEWRITER) {
                    return BlockActionResult::PassToDefaultBlockAction;
                }
                if $kind == Kind::Modulating && args.item_stack.is_empty() {
                    // The screen is the client's; the server has nothing to do.
                    return BlockActionResult::SuccessServer;
                }
                set_frequency(&args)
            }

            /// `canConnectRedstone`: every side.
            fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
                true
            }

            /// `isSignalSource` and `getSignal`: what it received, when
            /// powered.
            fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
                if !flag(args.state.id, "powered") {
                    return 0;
                }
                receiver_at(args.world, args.position)
                    .map_or(0, |receiver| receiver.received_signal().clamp(0, 15) as u8)
            }

            /// `getDirectSignal`: strongly only into the block it faces.
            fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
                if facing_of(args.state.id) != Some(args.direction) {
                    return 0;
                }
                self.get_weak_redstone_power(args)
            }
        }
    };
}

receiver_block!(
    DirectionalLinkedReceiverBlock,
    DIRECTIONAL,
    Kind::Directional
);
receiver_block!(ModulatingLinkedReceiverBlock, MODULATING, Kind::Modulating);

/// Simulated's `DirectionalLinkedReceiverBlockEntity` and
/// `ModulatingLinkedReceiverBlockEntity`.
pub struct LinkedReceiverBlockEntity {
    kind: Kind,
    position: BlockPos,
    data: Mutex<ReceiverData>,
}

impl LinkedReceiverBlockEntity {
    /// A fresh receiver of `kind` at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(kind: &'static str, position: BlockPos) -> Self {
        Self {
            kind: Kind::of(kind),
            position,
            data: Mutex::new(ReceiverData::default()),
        }
    }

    pub(in crate::mods::simulated) fn read(
        kind: &'static str,
        nbt: &NbtCompound,
        position: BlockPos,
    ) -> Self {
        let receiver = Self::new(kind, position);
        {
            let mut data = receiver.lock();
            if let Some(first) = nbt.get_compound("FrequencyFirst")
                && let Some(stack) = ItemStack::read_item_stack(first)
            {
                data.first = stack;
            }
            if let Some(last) = nbt.get_compound("FrequencyLast")
                && let Some(stack) = ItemStack::read_item_stack(last)
            {
                data.last = stack;
            }
            data.received_signal = nbt.get_int("Receive").unwrap_or(0);
            data.raw_signal_value = nbt
                .get_float("ReceivedValue")
                .map_or_else(|| nbt.get_double("ReceivedValue").unwrap_or(0.0), f64::from);
            data.received_changed = nbt.get_bool("ReceivedChanged").unwrap_or(false);
            if receiver.kind == Kind::Modulating {
                data.min_range = nbt.get_int("MinRange").unwrap_or(8);
                data.max_range = nbt.get_int("MaxRange").unwrap_or(64);
                data.distance_to_closest = nbt.get_double("DistanceToClosest").unwrap_or(0.0);
                data.old_distance_to_closest = data.distance_to_closest;
            }
        }
        receiver
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReceiverData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn frequency(&self) -> FrequencyPair {
        // One guard: two locks of the same mutex in one expression deadlock.
        let data = self.lock();
        FrequencyPair::from_stacks(&data.first, &data.last)
    }

    /// `getReceivedSignal`.
    fn received_signal(&self) -> i32 {
        self.lock().received_signal
    }

    /// `sendData`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `LinkBehaviour.setFrequency`.
    fn set_frequency(&self, world: &Arc<World>, first_slot: bool, stack: &ItemStack) {
        let (old, new) = {
            let mut data = self.lock();
            let old = FrequencyPair::from_stacks(&data.first, &data.last);
            let one = stack.copy_with_count(1);
            if first_slot {
                data.first = one;
            } else {
                data.last = one;
            }
            (old, FrequencyPair::from_stacks(&data.first, &data.last))
        };
        if old != new {
            if let Some(old) = self.lock().registered.take() {
                redstone_link::leave_frequency(world, old, self.position);
            }
            redstone_link::register_receiver(world, new, self.position);
            self.lock().registered = Some(new);
        }
        self.sync(world);
    }

    /// `setSignal`.
    fn set_signal(&self, power: i32, raw_value: f64) {
        let mut data = self.lock();
        if data.received_signal != power || raw_value != data.raw_signal_value {
            data.received_changed = true;
        }
        data.received_signal = power;
        data.raw_signal_value = raw_value;
    }

    /// `updateSignal`: the strongest signal any transmitter on the receiver's
    /// frequency gives it, by where that transmitter stands.
    fn update_signal(&self, world: &Arc<World>) {
        if self.kind == Kind::Modulating {
            let mut data = self.lock();
            data.old_distance_to_closest = data.distance_to_closest;
            data.distance_to_closest = RANGE_LIMIT;
        }
        let normal = facing_of(world.get_block_state_id(&self.position))
            .map(|facing| facing.to_offset().to_f64());
        let mut new_signal = 0;
        let mut raw_value = 0.0;
        let here = shown(world, &self.position);
        for (at, strength) in redstone_link::live_transmitters(world, self.frequency()) {
            if strength <= 0 {
                continue;
            }
            let relative = shown(world, &at).sub(&here);
            let (signal, value) = self.signal_from_link(normal, relative, strength);
            if signal > new_signal {
                new_signal = signal;
                raw_value = value;
            }
        }
        self.set_signal(new_signal, raw_value);
    }

    /// `getSignalFromLink`: the signal a transmitter at `relative` gives
    /// with `strength`; `normal` is the way the receiver faces.
    fn signal_from_link(
        &self,
        normal: Option<Vector3<f64>>,
        relative: Vector3<f64>,
        strength: i32,
    ) -> (i32, f64) {
        let length = relative.length();
        match self.kind {
            Kind::Directional => {
                let Some(normal) = normal else {
                    return (0, 0.0);
                };
                if length * length > LINK_RANGE_SQ {
                    return (0, 0.0);
                }
                let dot = relative.dot(&normal) / length;
                if dot < 0.0 {
                    return (0, 0.0);
                }
                let angle = dot.asin();
                self.lock().angle_to_closest = dot.acos();
                let scalar = ((angle / std::f64::consts::PI) * 2.0).clamp(0.0, 1.0);
                (
                    (scalar * f64::from(strength)).ceil() as i32,
                    angle.to_degrees(),
                )
            }
            Kind::Modulating => {
                let mut data = self.lock();
                if data.distance_to_closest > length {
                    data.distance_to_closest = length;
                }
                let (min, max) = (data.min_range, data.max_range);
                if length > f64::from(max) {
                    return (0, 0.0);
                }
                if min == max {
                    return (strength, length);
                }
                let scalar = ((length - f64::from(max)) / f64::from(min - max)).clamp(0.0, 1.0);
                ((scalar * f64::from(strength)).ceil() as i32, length)
            }
        }
    }

    /// `remove`: the block it is attached to hears of it.
    fn tell_attached(&self, world: &Arc<World>) {
        world.update_neighbors(&self.position, None);
        if let Some(facing) = facing_of(world.get_block_state_id(&self.position)) {
            let attached_pos = self.position.offset(facing.opposite().to_offset());
            world.update_neighbors(&attached_pos, None);
        }
    }
}

impl BlockEntity for LinkedReceiverBlockEntity {
    /// `tick`: the receiver joins its network, reads the transmitters, and
    /// its `POWERED` flag follows what it received.
    fn tick(&self, world: &Arc<World>) {
        let freq = self.frequency();
        if self.lock().registered != Some(freq) {
            if let Some(old) = self.lock().registered.take() {
                redstone_link::leave_frequency(world, old, self.position);
            }
            redstone_link::register_receiver(world, freq, self.position);
            self.lock().registered = Some(freq);
        }
        self.update_signal(world);
        let received = self.received_signal();
        let state = world.get_block_state_id(&self.position);
        if (received > 0) != flag(state, "powered")
            && let Some(next) =
                set_flag(Block::from_state_id(state), state, "powered", received > 0)
        {
            self.lock().received_changed = true;
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }
        if std::mem::take(&mut self.lock().received_changed) {
            self.tell_attached(world);
        }
        if self.kind == Kind::Modulating {
            let (distance, old) = {
                let data = self.lock();
                (data.distance_to_closest, data.old_distance_to_closest)
            };
            if distance != old {
                self.sync(world);
            }
        }
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        let mut first = NbtCompound::new();
        if !data.first.is_empty() {
            data.first.write_item_stack(&mut first);
        }
        nbt.put_compound("FrequencyFirst", first);
        let mut last = NbtCompound::new();
        if !data.last.is_empty() {
            data.last.write_item_stack(&mut last);
        }
        nbt.put_compound("FrequencyLast", last);
        nbt.put_int("Receive", data.received_signal);
        nbt.put_double("ReceivedValue", data.raw_signal_value);
        nbt.put_bool("ReceivedChanged", data.received_changed);
        if self.kind == Kind::Modulating {
            nbt.put_int("MinRange", data.min_range);
            nbt.put_int("MaxRange", data.max_range);
            nbt.put_double("DistanceToClosest", data.distance_to_closest);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(DIRECTIONAL, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        match self.kind {
            Kind::Directional => DIRECTIONAL,
            Kind::Modulating => MODULATING,
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `sendData`: the client draws the receiver by what it received.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `remove`: it leaves its network.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        if let Some(old) = self.lock().registered.take() {
            redstone_link::leave_frequency(world, old, *position);
        }
        self.tell_attached(world);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `ConfigureModulatingLinkedRecieverPacket`: a player near the receiver sets
/// its minimum and its maximum range.
pub fn configure(player: &Arc<Player>, data: &[u8]) {
    let int = |at: usize| {
        data.get(at..at + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(i32::from_be_bytes)
    };
    let (Some(position), Some(min), Some(max)) = (read_block_pos(data, 0), int(8), int(12)) else {
        return;
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position())
        || !world.block_within_squared_range(player, &position, CONFIGURE_RANGE_SQUARED)
    {
        return;
    }
    let Some(receiver) = receiver_at(&world, &position) else {
        return;
    };
    if receiver.kind != Kind::Modulating {
        return;
    }
    let mut receiver_data = receiver.lock();
    receiver_data.min_range = min;
    receiver_data.max_range = max;
    drop(receiver_data);
    receiver.sync(&world);
}
