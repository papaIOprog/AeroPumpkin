//! Create's wireless redstone links, lectern controllers, and linked controller
//! handheld remotes.
//!
//! Ported from `com.simibubi.create.content.redstone.link` and `link.controller`
//! (`RedstoneLinkBlock`, `RedstoneLinkBlockEntity`, `RedstoneLinkNetworkHandler`,
//! `LecternControllerBlock`, `LecternControllerBlockEntity`, `LinkedControllerItem`,
//! `LinkedControllerMenu`, `LinkedControllerServerHandler`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dashmap::DashMap;
use pumpkin_data::data_component_impl::DyedColorImpl;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::Inventory;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
    SharedScreenHandler,
};
use pumpkin_inventory::slot::NormalSlot;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::modded_component::{ModdedComponentCodec, register_modded_component};
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::decoration::{bool_str, direction_name, facing_of, flag, set_props};
use super::logistics::inventory::{self, SlotBuffer};
use super::wrench;
use crate::block::blocks::redstone::get_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, EmitsRedstonePowerArgs, GetComparatorOutputArgs,
    GetRedstonePowerArgs, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs,
    OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::is_item;
use crate::world::World;

/// Block / BE / Item / Menu / Component IDs.
pub const REDSTONE_LINK: &str = "create:redstone_link";
pub const LECTERN_CONTROLLER: &str = "create:lectern_controller";
pub const LINKED_CONTROLLER: &str = "create:linked_controller";
pub const LINKED_CONTROLLER_ITEMS: &str = "create:linked_controller_items";
pub const LINKED_CONTROLLER_MENU: &str = "create:linked_controller";

/// C2S packet channels (`AllPackets.java`).
pub const LINKED_CONTROLLER_INPUT: &str = "create:linked_controller_input";
pub const LINKED_CONTROLLER_BIND: &str = "create:linked_controller_bind";
pub const LINKED_CONTROLLER_USE_LECTERN: &str = "create:linked_controller_use_lectern";

/// `CLogistics.linkRange` default (256 blocks).
const LINK_RANGE: f64 = 256.0;
pub(in crate::mods) const LINK_RANGE_SQ: f64 = LINK_RANGE * LINK_RANGE;
/// `LinkedControllerServerHandler.TIMEOUT` (ticks).
const MANUAL_TIMEOUT: i32 = 30;
/// 6 buttons x 2 frequency slots.
const CONTROLLER_SLOTS: usize = 12;

/// Registers the `create:linked_controller_items` data component codec.
pub fn register_components() {
    register_modded_component(
        LINKED_CONTROLLER_ITEMS,
        ModdedComponentCodec::ItemContainerContents,
    );
}

// ---------------------------------------------------------------------------
// Frequency key & per-dimension wireless network
// ---------------------------------------------------------------------------

/// `RedstoneLinkNetworkHandler.Frequency`: equal iff same Item and same dyed color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrequencyKey {
    item_id: u16,
    dyed_color: i32,
}

impl FrequencyKey {
    pub const EMPTY: Self = Self {
        item_id: 0,
        dyed_color: -1,
    };

    #[must_use]
    pub fn from_stack(stack: &ItemStack) -> Self {
        if stack.is_empty() {
            return Self::EMPTY;
        }
        let color = stack
            .get_data_component::<DyedColorImpl>()
            .map_or(-1, |d| d.rgb);
        Self {
            item_id: stack.item.id,
            dyed_color: color,
        }
    }
}

/// Ordered pair `(first, last)` identifying a wireless redstone channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrequencyPair(pub FrequencyKey, pub FrequencyKey);

impl FrequencyPair {
    #[must_use]
    pub fn from_stacks(first: &ItemStack, last: &ItemStack) -> Self {
        Self(
            FrequencyKey::from_stack(first),
            FrequencyKey::from_stack(last),
        )
    }
}

struct ManualEntry {
    freq: FrequencyPair,
    pos: BlockPos,
    ticks_left: i32,
}

#[derive(Default)]
struct DimensionNetwork {
    /// Registered transmitter positions per frequency pair.
    transmitters: HashMap<FrequencyPair, Vec<BlockPos>>,
    /// Registered receiver positions per frequency pair.
    receivers: HashMap<FrequencyPair, Vec<BlockPos>>,
    /// Active handheld/lectern controller button presses per player UUID.
    manual: HashMap<Uuid, Vec<ManualEntry>>,
    /// Simulated's typewriters with a key pressed on each frequency pair,
    /// which transmit 15 from the typewriter until it is released.
    typing: HashMap<FrequencyPair, Vec<BlockPos>>,
}

static NETWORKS: OnceLock<DashMap<String, Mutex<DimensionNetwork>>> = OnceLock::new();

fn dim_key(world: &World) -> String {
    world.dimension.minecraft_name.to_owned()
}

fn with_network<R>(world: &World, f: impl FnOnce(&mut DimensionNetwork) -> R) -> R {
    let map = NETWORKS.get_or_init(DashMap::new);
    let key = dim_key(world);
    let entry = map
        .entry(key)
        .or_insert_with(|| Mutex::new(DimensionNetwork::default()));
    let mut guard = entry
        .value()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

fn within_range(a: BlockPos, b: BlockPos) -> bool {
    let dx = f64::from(a.0.x - b.0.x);
    let dy = f64::from(a.0.y - b.0.y);
    let dz = f64::from(a.0.z - b.0.z);
    dx * dx + dy * dy + dz * dz <= LINK_RANGE_SQ
}

fn register_link(world: &World, freq: FrequencyPair, pos: BlockPos, transmitter: bool) {
    with_network(world, |net| {
        let list = if transmitter {
            net.transmitters.entry(freq).or_default()
        } else {
            net.receivers.entry(freq).or_default()
        };
        if !list.contains(&pos) {
            list.push(pos);
        }
    });
}

fn unregister_link(world: &World, freq: FrequencyPair, pos: BlockPos) {
    with_network(world, |net| {
        if let Some(list) = net.transmitters.get_mut(&freq) {
            list.retain(|&p| p != pos);
            if list.is_empty() {
                net.transmitters.remove(&freq);
            }
        }
        if let Some(list) = net.receivers.get_mut(&freq) {
            list.retain(|&p| p != pos);
            if list.is_empty() {
                net.receivers.remove(&freq);
            }
        }
    });
}

/// Recomputes received power for every receiver on `freq` within 256 blocks.
pub fn update_network(world: &Arc<World>, freq: FrequencyPair) {
    let (tx_positions, rx_positions, manual_positions, typing_positions) =
        with_network(world, |net| {
            let tx = net.transmitters.get(&freq).cloned().unwrap_or_default();
            let rx = net.receivers.get(&freq).cloned().unwrap_or_default();
            let typing = net.typing.get(&freq).cloned().unwrap_or_default();
            let mut manual = Vec::new();
            for entries in net.manual.values() {
                for e in entries {
                    if e.freq == freq && e.ticks_left > 0 {
                        manual.push(e.pos);
                    }
                }
            }
            (tx, rx, manual, typing)
        });

    // Gather live transmitter powers and prune dead entries.
    let (live_tx, dead_tx) = live_transmitters_in(
        world,
        freq,
        tx_positions,
        manual_positions,
        typing_positions,
    );

    let mut dead_rx: Vec<BlockPos> = Vec::new();
    for rx_pos in rx_positions {
        // Simulated's linked receivers read the transmitters themselves,
        // each tick, by their angle or distance; they only need to stay
        // on the network.
        if crate::mods::simulated::linked_receiver::receiver_at(world, &rx_pos).is_some() {
            continue;
        }
        let Some(link) = link_at(world, &rx_pos) else {
            dead_rx.push(rx_pos);
            continue;
        };
        if link.is_transmitter() || link.frequency_pair() != freq {
            dead_rx.push(rx_pos);
            continue;
        }
        let mut power = 0i32;
        for &(tx_pos, tx_power) in &live_tx {
            if tx_power > power && within_range(tx_pos, rx_pos) {
                power = tx_power.min(15);
                if power >= 15 {
                    break;
                }
            }
        }
        link.set_received_strength(power);
    }

    if !dead_tx.is_empty() || !dead_rx.is_empty() {
        with_network(world, |net| {
            if let Some(list) = net.transmitters.get_mut(&freq) {
                list.retain(|p| !dead_tx.contains(p));
            }
            if let Some(list) = net.typing.get_mut(&freq) {
                list.retain(|p| !dead_tx.contains(p));
            }
            if let Some(list) = net.receivers.get_mut(&freq) {
                list.retain(|p| !dead_rx.contains(p));
            }
        });
    }
}

/// The transmitters of `freq` that stand and give a signal, with their
/// strength: the registered ones among `tx_positions`, the handheld
/// controllers pressed, and the typewriter keys pressed; those gone are
/// `dead`.
fn live_transmitters_in(
    world: &Arc<World>,
    freq: FrequencyPair,
    tx_positions: Vec<BlockPos>,
    manual_positions: Vec<BlockPos>,
    typing_positions: Vec<BlockPos>,
) -> (Vec<(BlockPos, i32)>, Vec<BlockPos>) {
    let mut live_tx: Vec<(BlockPos, i32)> = Vec::new();
    let mut dead_tx: Vec<BlockPos> = Vec::new();
    for pos in tx_positions {
        if let Some(link) = link_at(world, &pos)
            && link.is_transmitter()
            && link.frequency_pair() == freq
        {
            live_tx.push((pos, link.transmitted_strength()));
        } else {
            dead_tx.push(pos);
        }
    }
    for pos in manual_positions {
        live_tx.push((pos, 15));
    }
    for pos in typing_positions {
        if crate::mods::simulated::typewriter::typing_at(world, &pos, freq) {
            live_tx.push((pos, 15));
        } else {
            dead_tx.push(pos);
        }
    }
    (live_tx, dead_tx)
}

/// The transmitters on `freq` in this dimension that give a signal now,
/// with their strength.
pub(in crate::mods) fn live_transmitters(
    world: &Arc<World>,
    freq: FrequencyPair,
) -> Vec<(BlockPos, i32)> {
    let (tx_positions, manual_positions, typing_positions) = with_network(world, |net| {
        let tx = net.transmitters.get(&freq).cloned().unwrap_or_default();
        let typing = net.typing.get(&freq).cloned().unwrap_or_default();
        let mut manual = Vec::new();
        for entries in net.manual.values() {
            for e in entries {
                if e.freq == freq && e.ticks_left > 0 {
                    manual.push(e.pos);
                }
            }
        }
        (tx, manual, typing)
    });
    live_transmitters_in(
        world,
        freq,
        tx_positions,
        manual_positions,
        typing_positions,
    )
    .0
}

/// A typewriter key on `freq` is pressed at `pos`, or let go: the network
/// settles again.
pub(in crate::mods) fn set_typing(
    world: &Arc<World>,
    freq: FrequencyPair,
    pos: BlockPos,
    active: bool,
) {
    with_network(world, |net| {
        let list = net.typing.entry(freq).or_default();
        if active {
            if !list.contains(&pos) {
                list.push(pos);
            }
        } else {
            list.retain(|&p| p != pos);
        }
    });
    update_network(world, freq);
}

/// A receiver that is not a redstone link joins `freq`'s network.
pub(in crate::mods) fn register_receiver(world: &World, freq: FrequencyPair, pos: BlockPos) {
    register_link(world, freq, pos, false);
}

/// A link or receiver leaves `freq`, which then settles again.
pub(in crate::mods) fn leave_frequency(world: &Arc<World>, freq: FrequencyPair, pos: BlockPos) {
    unregister_link(world, freq, pos);
    update_network(world, freq);
}

/// Ticks manual handheld/lectern linked controller timeouts once per world tick.
pub fn tick_world(world: &Arc<World>) {
    let expired: Vec<FrequencyPair> = with_network(world, |net| {
        let mut changed = Vec::new();
        net.manual.retain(|_, entries| {
            entries.retain_mut(|e| {
                e.ticks_left -= 1;
                if e.ticks_left <= 0 {
                    changed.push(e.freq);
                    false
                } else {
                    true
                }
            });
            !entries.is_empty()
        });
        changed
    });
    for freq in expired {
        update_network(world, freq);
    }
}

fn receive_manual_press(
    world: &Arc<World>,
    pos: BlockPos,
    player_id: Uuid,
    freqs: &[FrequencyPair],
    pressed: bool,
) {
    with_network(world, |net| {
        let entries = net.manual.entry(player_id).or_default();
        for &freq in freqs {
            if let Some(existing) = entries.iter_mut().find(|e| e.freq == freq) {
                existing.pos = pos;
                existing.ticks_left = if pressed { MANUAL_TIMEOUT } else { 0 };
            } else if pressed {
                entries.push(ManualEntry {
                    freq,
                    pos,
                    ticks_left: MANUAL_TIMEOUT,
                });
            }
        }
        if !pressed {
            entries.retain(|e| e.ticks_left > 0);
        }
    });
    for &freq in freqs {
        update_network(world, freq);
    }
}

// ---------------------------------------------------------------------------
// RedstoneLinkBlockEntity & RedstoneLinkBlock
// ---------------------------------------------------------------------------

struct LinkData {
    transmitter: bool,
    transmit: i32,
    receive: i32,
    received_changed: bool,
    freq_first: ItemStack,
    freq_last: ItemStack,
    registered: bool,
    linked_gauges: Vec<(BlockPos, String)>,
}

impl Default for LinkData {
    fn default() -> Self {
        Self {
            transmitter: true,
            transmit: 0,
            receive: 0,
            received_changed: false,
            freq_first: ItemStack::EMPTY.clone(),
            freq_last: ItemStack::EMPTY.clone(),
            registered: false,
            linked_gauges: Vec::new(),
        }
    }
}

/// Create's `RedstoneLinkBlockEntity` (`create:redstone_link`).
pub struct RedstoneLinkBlockEntity {
    position: BlockPos,
    data: Mutex<LinkData>,
}

impl RedstoneLinkBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(LinkData::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.transmitter = nbt.get_bool("Transmitter").unwrap_or(true);
        d.receive = nbt.get_int("Receive").unwrap_or(0).clamp(0, 15);
        d.received_changed = nbt.get_bool("ReceivedChanged").unwrap_or(false);
        let last_pos = nbt.get_long("LastKnownPosition");
        let new_pos = last_pos.is_some_and(|p| p != position.as_long());
        if !new_pos {
            d.transmit = nbt.get_int("Transmit").unwrap_or(0).clamp(0, 15);
        }
        if let Some(first) = nbt.get_compound("FrequencyFirst")
            && let Some(stack) = ItemStack::read_item_stack(first)
        {
            d.freq_first = stack;
        }
        if let Some(last) = nbt.get_compound("FrequencyLast")
            && let Some(stack) = ItemStack::read_item_stack(last)
        {
            d.freq_last = stack;
        }
        if let Some(list) = nbt.get_list("LinkedGauges") {
            for tag in list {
                if let Some(c) = tag.extract_compound()
                    && let Some(p) = inventory::read_block_pos(c, "pos")
                    && let Some(slot) = c.get_string("slot")
                {
                    d.linked_gauges.push((p, slot.to_owned()));
                }
            }
        }
        drop(d);
        be
    }

    #[must_use]
    pub fn is_transmitter(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transmitter
    }

    #[must_use]
    pub fn transmitted_strength(&self) -> i32 {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transmit
    }

    #[must_use]
    pub fn received_strength(&self) -> i32 {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .receive
    }

    #[must_use]
    pub fn frequency_pair(&self) -> FrequencyPair {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        FrequencyPair::from_stacks(&d.freq_first, &d.freq_last)
    }

    #[must_use]
    pub fn frequency_stacks(&self) -> (ItemStack, ItemStack) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (d.freq_first.clone(), d.freq_last.clone())
    }

    pub fn set_frequency(&self, world: &Arc<World>, first_slot: bool, stack: &ItemStack) {
        let (old_freq, new_freq, tx) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let old = FrequencyPair::from_stacks(&d.freq_first, &d.freq_last);
            let one = if stack.is_empty() {
                ItemStack::EMPTY.clone()
            } else {
                stack.copy_with_count(1)
            };
            if first_slot {
                d.freq_first = one;
            } else {
                d.freq_last = one;
            }
            let new = FrequencyPair::from_stacks(&d.freq_first, &d.freq_last);
            d.registered = true;
            (old, new, d.transmitter)
        };
        if old_freq != new_freq {
            unregister_link(world, old_freq, self.position);
            update_network(world, old_freq);
        }
        register_link(world, new_freq, self.position, tx);
        update_network(world, new_freq);
        self.sync(world);
    }

    pub fn transmit(&self, world: &Arc<World>, strength: i32) {
        let clamped = strength.clamp(0, 15);
        let (changed, freq) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let old = d.transmit;
            d.transmit = clamped;
            (
                old != clamped,
                FrequencyPair::from_stacks(&d.freq_first, &d.freq_last),
            )
        };
        if changed {
            update_network(world, freq);
            self.sync(world);
        }
    }

    fn set_received_strength(&self, strength: i32) {
        let clamped = strength.clamp(0, 15);
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.receive != clamped {
            d.receive = clamped;
            d.received_changed = true;
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for RedstoneLinkBlockEntity {
    fn resource_location(&self) -> &'static str {
        REDSTONE_LINK
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let state_block = Block::from_state_id(state);
        if state_block.name != REDSTONE_LINK {
            return;
        }
        let want_tx = !flag(state, "receiver");
        let (need_reregister, old_freq, new_freq, rx_power, rx_changed) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let freq = FrequencyPair::from_stacks(&d.freq_first, &d.freq_last);
            let rereg = !d.registered || d.transmitter != want_tx;
            if rereg {
                d.transmitter = want_tx;
                d.registered = true;
                if want_tx {
                    d.receive = 0;
                } else {
                    d.transmit = 0;
                }
            }
            let ch = d.received_changed;
            d.received_changed = false;
            (rereg, freq, freq, d.receive, ch)
        };

        if need_reregister {
            unregister_link(world, old_freq, self.position);
            register_link(world, new_freq, self.position, want_tx);
            update_network(world, new_freq);
        }

        if !want_tx {
            let should_power = rx_power > 0;
            if flag(state, "powered") != should_power {
                let next = set_props(state_block, state, &[("powered", bool_str(should_power))]);
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            }
            if rx_changed {
                world.update_neighbors(&self.position, None);
                if let Some(facing) = facing_of(state) {
                    let attached = self.position.offset(facing.opposite().to_offset());
                    world.update_neighbors(&attached, None);
                }
                self.sync(world);
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Transmitter", d.transmitter);
        nbt.put_int("Receive", d.receive);
        nbt.put_bool("ReceivedChanged", d.received_changed);
        nbt.put_int("Transmit", d.transmit);
        let mut f1 = NbtCompound::new();
        if !d.freq_first.is_empty() {
            d.freq_first.write_item_stack(&mut f1);
        }
        nbt.put_compound("FrequencyFirst", f1);
        let mut f2 = NbtCompound::new();
        if !d.freq_last.is_empty() {
            d.freq_last.write_item_stack(&mut f2);
        }
        nbt.put_compound("FrequencyLast", f2);
        nbt.put_long("LastKnownPosition", self.position.as_long());
        if !d.linked_gauges.is_empty() {
            let list: Vec<NbtTag> = d
                .linked_gauges
                .iter()
                .map(|(p, slot)| {
                    let mut c = NbtCompound::new();
                    inventory::write_block_pos(&mut c, "pos", *p);
                    c.put_string("slot", slot.clone());
                    NbtTag::Compound(c)
                })
                .collect();
            nbt.put("LinkedGauges", NbtTag::List(list));
        }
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
pub fn link_at(world: &World, pos: &BlockPos) -> Option<Arc<RedstoneLinkBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// `RedstoneLinkBlock.getPower`: strongest signal from all 6 sides plus UP from
/// every side except the attached block face.
pub(crate) fn redstone_link_power(world: &World, pos: &BlockPos, facing: BlockDirection) -> u8 {
    let mut power = 0u8;
    let attached_side = facing.opposite();
    for dir in BlockDirection::all() {
        let neighbor = pos.offset(dir.to_offset());
        let (nb, ns) = world.get_block_and_state(&neighbor);
        power = power.max(get_redstone_power(nb, ns, world, &neighbor, dir));
        if dir != attached_side {
            power = power.max(get_redstone_power(
                nb,
                ns,
                world,
                &neighbor,
                BlockDirection::Up,
            ));
        }
    }
    power.min(15)
}

fn toggle_link_mode(world: &Arc<World>, pos: &BlockPos) -> BlockActionResult {
    let (block, state) = world.get_block_and_state(pos);
    if block.name != REDSTONE_LINK {
        return BlockActionResult::Pass;
    }
    let was_receiver = flag(state.id, "receiver");
    let now_receiver = !was_receiver;
    let facing = facing_of(state.id).unwrap_or(BlockDirection::Up);
    let power = redstone_link_power(world, pos, facing);
    let next = set_props(
        block,
        state.id,
        &[
            ("receiver", bool_str(now_receiver)),
            ("powered", bool_str(!now_receiver && power > 0)),
        ],
    );
    world.set_block_state(pos, next, BlockFlags::NOTIFY_ALL);
    if let Some(link) = link_at(world, pos) {
        link.transmit(world, if now_receiver { 0 } else { i32::from(power) });
    }
    world.schedule_block_tick(block, *pos, 1, TickPriority::Normal);
    BlockActionResult::Success
}

/// Create's `RedstoneLinkBlock` (`create:redstone_link`).
pub struct RedstoneLinkBlock;

impl BlockMetadata for RedstoneLinkBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[REDSTONE_LINK])
    }
}

impl BlockBehaviour for RedstoneLinkBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let facing = facing_of(args.state.id).unwrap_or(BlockDirection::Up);
        let support = args.position.offset(facing.opposite().to_offset());
        !world.get_block_state(&support).replaceable()
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args.direction.opposite();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("powered", "false"),
                ("receiver", "false"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(RedstoneLinkBlockEntity::new(*args.position)));
        }
        let state = args.world.get_block_state_id(args.position);
        let facing = facing_of(state).unwrap_or(BlockDirection::Up);
        let is_tx = !flag(state, "receiver");
        if let Some(link) = link_at(args.world, args.position) {
            let freq = link.frequency_pair();
            register_link(args.world, freq, *args.position, is_tx);
            if is_tx {
                let p = redstone_link_power(args.world, args.position, facing);
                link.transmit(args.world, i32::from(p));
                if (p > 0) != flag(state, "powered") {
                    let next = set_props(args.block, state, &[("powered", bool_str(p > 0))]);
                    args.world
                        .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                }
            } else {
                update_network(args.world, freq);
            }
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let facing = facing_of(state).unwrap_or(BlockDirection::Up);
        let support = args.position.offset(facing.opposite().to_offset());
        if args.world.get_block_state(&support).replaceable() {
            args.world
                .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
            return;
        }
        if !flag(state, "receiver") {
            args.world
                .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if flag(state, "receiver") {
            return;
        }
        let facing = facing_of(state).unwrap_or(BlockDirection::Up);
        let p = redstone_link_power(args.world, args.position, facing);
        let powered = p > 0;
        if flag(state, "powered") != powered {
            let next = set_props(args.block, state, &[("powered", bool_str(powered))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
        if let Some(link) = link_at(args.world, args.position) {
            link.transmit(args.world, i32::from(p));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(link) = link_at(args.world, args.position)
        {
            let freq = link.frequency_pair();
            unregister_link(args.world, freq, *args.position);
            update_network(args.world, freq);
        }
    }

    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        flag(args.state.id, "receiver") && flag(args.state.id, "powered")
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if !flag(args.state.id, "receiver") {
            return 0;
        }
        link_at(args.world, args.position).map_or(0, |l| l.received_strength() as u8)
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if !flag(args.state.id, "receiver") {
            return 0;
        }
        if facing_of(args.state.id) == Some(args.direction) {
            link_at(args.world, args.position).map_or(0, |l| l.received_strength() as u8)
        } else {
            0
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return toggle_link_mode(args.world, args.position);
        }
        let Some(link) = link_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let state = args.world.get_block_state_id(args.position);
        let first_slot = hit_is_first_frequency_slot(state, args.hit);
        link.set_frequency(args.world, first_slot, ItemStack::EMPTY);
        args.world.play_sound_fine(
            Sound::EntityItemFrameAddItem,
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            0.25,
            0.1,
        );
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            return toggle_link_mode(args.world, args.position);
        }
        if is_item(args.item_stack, LINKED_CONTROLLER) {
            return BlockActionResult::Pass;
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(link) = link_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let state = args.world.get_block_state_id(args.position);
        let first_slot = hit_is_first_frequency_slot(state, args.hit);
        link.set_frequency(args.world, first_slot, args.item_stack);
        args.world.play_sound_fine(
            Sound::EntityItemFrameAddItem,
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            0.25,
            0.1,
        );
        BlockActionResult::Success
    }
}

fn hit_is_first_frequency_slot(
    state: BlockStateId,
    hit: &crate::block::BlockHitResult<'_>,
) -> bool {
    let facing = facing_of(state).unwrap_or(BlockDirection::Up);
    let local = hit.cursor_pos;
    match facing {
        BlockDirection::Up | BlockDirection::Down => f64::from(local.z) >= 0.5,
        _ => f64::from(local.y) >= 0.5,
    }
}

// ---------------------------------------------------------------------------
// LecternControllerBlockEntity & LecternControllerBlock
// ---------------------------------------------------------------------------

struct LecternControllerData {
    items: [ItemStack; CONTROLLER_SLOTS],
    user: Option<Uuid>,
}

impl Default for LecternControllerData {
    fn default() -> Self {
        Self {
            items: std::array::from_fn(|_| ItemStack::EMPTY.clone()),
            user: None,
        }
    }
}

/// Create's `LecternControllerBlockEntity` (`create:lectern_controller`).
pub struct LecternControllerBlockEntity {
    position: BlockPos,
    data: Mutex<LecternControllerData>,
}

impl LecternControllerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(LecternControllerData::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = nbt.get_list("ControllerData") {
            read_controller_items_from_list(list, &mut d.items);
        }
        d.user = nbt.get_uuid("User");
        drop(d);
        be
    }

    pub fn set_items(&self, world: &Arc<World>, items: [ItemStack; CONTROLLER_SLOTS]) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items = items;
        self.sync(world);
    }

    fn button_freq(&self, button: usize) -> Option<FrequencyPair> {
        if button >= 6 {
            return None;
        }
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(FrequencyPair::from_stacks(
            &d.items[button * 2],
            &d.items[button * 2 + 1],
        ))
    }

    fn is_used_by(&self, player: &Player) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .user
            == Some(player.gameprofile.id)
    }

    fn try_start_using(&self, world: &Arc<World>, player: &Player) -> bool {
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.user.is_some() {
            return false;
        }
        d.user = Some(player.gameprofile.id);
        drop(d);
        self.sync(world);
        true
    }

    fn try_stop_using(&self, world: &Arc<World>, player: &Player) {
        let changed = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if d.user == Some(player.gameprofile.id) {
                d.user = None;
                true
            } else {
                false
            }
        };
        if changed {
            self.sync(world);
        }
    }

    fn make_controller_stack(&self) -> ItemStack {
        let Some(item) = Item::from_registry_key(LINKED_CONTROLLER) else {
            return ItemStack::EMPTY.clone();
        };
        let mut stack = ItemStack::new(1, item);
        let items = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .clone();
        write_controller_items_to_stack(&mut stack, &items);
        stack
    }

    fn drop_controller(&self, world: &Arc<World>) {
        let stack = self.make_controller_stack();
        if !stack.is_empty() {
            let at = self.position.to_centered_f64() + Vector3::new(0.0, 0.5, 0.0);
            world.drop_stack_at(at, Vector3::default(), stack);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for LecternControllerBlockEntity {
    fn resource_location(&self) -> &'static str {
        LECTERN_CONTROLLER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let user = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .user;
        let Some(uid) = user else {
            return;
        };
        let still_valid = world.get_player_by_uuid(uid).is_some_and(|p| {
            let dist_sq = p
                .get_entity()
                .pos
                .load()
                .squared_distance_to_vec(&self.position.to_centered_f64());
            dist_sq <= 64.0
        });
        if !still_valid {
            self.data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .user = None;
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put(
            "ControllerData",
            NbtTag::List(write_controller_items_to_list(&d.items)),
        );
        if let Some(uid) = d.user {
            nbt.put_uuid("User", uid);
        }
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
pub fn lectern_at(world: &World, pos: &BlockPos) -> Option<Arc<LecternControllerBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `LecternControllerBlock` (`create:lectern_controller`).
pub struct LecternControllerBlock;

impl BlockMetadata for LecternControllerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[LECTERN_CONTROLLER])
    }
}

impl BlockBehaviour for LecternControllerBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("has_book", "true"),
                ("powered", "false"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(LecternControllerBlockEntity::new(*args.position)));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = lectern_at(args.world, args.position)
        {
            be.drop_controller(args.world);
        }
    }

    fn get_comparator_output(&self, _args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(15)
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let Some(be) = lectern_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if args.player.get_entity().is_sneaking() {
            // Revert to vanilla lectern and drop controller.
            let state = args.world.get_block_state_id(args.position);
            let facing = facing_of(state).unwrap_or(BlockDirection::North);
            let powered = flag(state, "powered");
            let facing_prop = pumpkin_data::Property::from_str_pair("facing", direction_name(facing))
                .unwrap_or(pumpkin_data::Property::Facing(
                    pumpkin_data::block_properties::Facing::North,
                ));
            let vanilla_props = Block::LECTERN.from_properties(&[
                facing_prop,
                pumpkin_data::Property::HasBook(false),
                pumpkin_data::Property::Powered(powered),
            ]);
            let next_id = vanilla_props.to_state_id(&Block::LECTERN);
            args.world
                .set_block_state(args.position, next_id, BlockFlags::NOTIFY_ALL);
            return BlockActionResult::Success;
        }
        if be.try_start_using(args.world, args.player) {
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking()
            && is_item(args.item_stack, LINKED_CONTROLLER)
            && let Some(be) = lectern_at(args.world, args.position)
        {
            let old_stack = be.make_controller_stack();
            let new_items = read_controller_items_from_stack(args.item_stack);
            be.set_items(args.world, new_items);
            *args.item_stack = old_stack;
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// LinkedControllerItem, LinkedControllerMenu & Packet Handlers
// ---------------------------------------------------------------------------

fn write_controller_items_to_list(items: &[ItemStack; CONTROLLER_SLOTS]) -> Vec<NbtTag> {
    let mut out = Vec::new();
    for (slot, stack) in items.iter().enumerate() {
        if stack.is_empty() {
            continue;
        }
        let mut item_nbt = NbtCompound::new();
        stack.write_item_stack(&mut item_nbt);
        let mut entry = NbtCompound::new();
        entry.put_int("slot", slot as i32);
        entry.put_compound("item", item_nbt);
        out.push(NbtTag::Compound(entry));
    }
    out
}

fn read_controller_items_from_list(list: &[NbtTag], out: &mut [ItemStack; CONTROLLER_SLOTS]) {
    for tag in list {
        if let Some(entry) = tag.extract_compound()
            && let Some(slot) = inventory::read_int_widened(entry, "slot")
            && let Ok(idx) = usize::try_from(slot)
            && idx < CONTROLLER_SLOTS
            && let Some(item_nbt) = entry.get_compound("item")
            && let Some(stack) = ItemStack::read_item_stack(item_nbt)
        {
            out[idx] = stack;
        }
    }
}

fn read_controller_items_from_stack(stack: &ItemStack) -> [ItemStack; CONTROLLER_SLOTS] {
    let mut out = std::array::from_fn(|_| ItemStack::EMPTY.clone());
    if let Some(id) = mods::data_component_type_id(LINKED_CONTROLLER_ITEMS)
        && let Some(NbtTag::List(list)) = stack.get_modded_component(id)
    {
        read_controller_items_from_list(list, &mut out);
    }
    out
}

fn write_controller_items_to_stack(stack: &mut ItemStack, items: &[ItemStack; CONTROLLER_SLOTS]) {
    if let Some(id) = mods::data_component_type_id(LINKED_CONTROLLER_ITEMS) {
        stack.set_modded_component(id, NbtTag::List(write_controller_items_to_list(items)));
    }
}

/// 48-slot `LinkedControllerMenu` (36 player + 12 ghost frequency slots).
pub struct LinkedControllerScreenHandler {
    behaviour: ScreenHandlerBehaviour,
    ghosts: Arc<SlotBuffer>,
    hotbar_slot: usize,
    saved: AtomicBool,
}

impl LinkedControllerScreenHandler {
    fn new(
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        hotbar_slot: usize,
        initial: [ItemStack; CONTROLLER_SLOTS],
    ) -> Self {
        let ghosts = Arc::new(SlotBuffer::new(CONTROLLER_SLOTS));
        for (i, stack) in initial.into_iter().enumerate() {
            ghosts.set_stack(i, stack);
        }
        let mut handler = Self {
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
            ghosts: Arc::clone(&ghosts),
            hotbar_slot,
            saved: AtomicBool::new(false),
        };
        // 0..26 main player inventory (9..35), 27..35 hotbar (0..8).
        for row in 0..3 {
            for col in 0..9 {
                let idx = col + row * 9 + 9;
                handler.add_slot(Arc::new(NormalSlot::new(
                    Arc::clone(player_inventory) as Arc<dyn Inventory>,
                    idx,
                )));
            }
        }
        for col in 0..9 {
            handler.add_slot(Arc::new(NormalSlot::new(
                Arc::clone(player_inventory) as Arc<dyn Inventory>,
                col,
            )));
        }
        // 36..47 ghost slots (0..11).
        for slot in 0..CONTROLLER_SLOTS {
            handler.add_slot(Arc::new(
                crate::mods::create::logistics::redstone_requester::GhostSlot::new(
                    Arc::clone(&ghosts) as Arc<dyn Inventory>,
                    slot,
                ),
            ));
        }
        handler
    }

    pub fn set_ghost(&self, slot: usize, stack: &ItemStack) {
        if slot < CONTROLLER_SLOTS {
            let one = if stack.is_empty() {
                ItemStack::EMPTY.clone()
            } else {
                stack.copy_with_count(1)
            };
            self.ghosts.set_stack(slot, one);
        }
    }

    pub fn clear_ghosts(&self) {
        for slot in 0..CONTROLLER_SLOTS {
            self.ghosts.set_stack(slot, ItemStack::EMPTY.clone());
        }
    }

    fn save_to_player(&self, player: &dyn InventoryPlayer) {
        if self.saved.swap(true, Ordering::Relaxed) {
            return;
        }
        let stacks = self.ghosts.stacks();
        let arr: [ItemStack; CONTROLLER_SLOTS] = std::array::from_fn(|i| {
            stacks
                .get(i)
                .cloned()
                .unwrap_or_else(|| ItemStack::EMPTY.clone())
        });
        let inv = player.get_inventory();
        let current = inv.get_stack(self.hotbar_slot);
        if is_item(&current, LINKED_CONTROLLER) {
            let mut updated = current;
            write_controller_items_to_stack(&mut updated, &arr);
            inv.set_stack(self.hotbar_slot, updated);
        }
    }
}

impl ScreenHandler for LinkedControllerScreenHandler {
    fn on_closed(&mut self, player: &dyn InventoryPlayer) {
        self.save_to_player(player);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, _slot_index: i32) -> ItemStack {
        ItemStack::EMPTY.clone()
    }
}

/// Handles `create:submit_ghost_item` if player currently has `LinkedControllerMenu` open.
pub fn try_handle_ghost_item(player: &Player, slot: usize, stack: &ItemStack) -> bool {
    let handler = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let guard = handler.lock().ok();
    if let Some(h) = guard
        && let Some(menu) = h.as_any().downcast_ref::<LinkedControllerScreenHandler>()
    {
        menu.set_ghost(slot, stack);
        return true;
    }
    false
}

/// Handles `create:clear_container` if player currently has `LinkedControllerMenu` open.
pub fn try_clear_ghost_menu(player: &Player) -> bool {
    let handler = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let guard = handler.lock().ok();
    if let Some(h) = guard
        && let Some(menu) = h.as_any().downcast_ref::<LinkedControllerScreenHandler>()
    {
        menu.clear_ghosts();
        return true;
    }
    false
}

struct LinkedControllerScreenFactory {
    hotbar_slot: usize,
    initial: [ItemStack; CONTROLLER_SLOTS],
}

impl ScreenHandlerFactory for LinkedControllerScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        Some(Arc::new(Mutex::new(LinkedControllerScreenHandler::new(
            sync_id,
            player_inventory,
            self.hotbar_slot,
            self.initial.clone(),
        ))) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::translate("item.create.linked_controller", [])
    }
}

/// Create's `LinkedControllerItem` (`create:linked_controller`).
pub struct LinkedControllerItem;

impl ItemMetadata for LinkedControllerItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[LINKED_CONTROLLER])
    }
}

impl ItemBehaviour for LinkedControllerItem {
    fn normal_use(&self, _item: &Item, player: &Player) {
        if !player.get_entity().is_sneaking() {
            return;
        }
        let Some(menu_id) = mods::menu_type_id(LINKED_CONTROLLER_MENU) else {
            return;
        };
        let hotbar_slot = player.inventory.get_selected_slot() as usize;
        let held = player.inventory.held_item();
        if !is_item(&held, LINKED_CONTROLLER) {
            return;
        }
        let initial = read_controller_items_from_stack(&held);
        let mut extra = Vec::new();
        if ItemStackSerializer(Cow::Borrowed(&held))
            .write(&mut extra)
            .is_err()
        {
            return;
        }
        let factory = LinkedControllerScreenFactory {
            hotbar_slot,
            initial,
        };
        let _ = player.open_modded_screen(&factory, menu_id, &extra, None);
    }

    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if block.id != Block::LECTERN.id {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        let state = world.get_block_state_id(&location);
        let has_book = block
            .properties(state)
            .is_some_and(|p| p.to_props().contains(&pumpkin_data::Property::HasBook(true)));
        if has_book {
            return BlockActionResult::Pass;
        }
        let Some(lc_block) = Block::from_registry_key(LECTERN_CONTROLLER) else {
            return BlockActionResult::Pass;
        };
        let facing = block
            .properties(state)
            .and_then(|p| {
                p.to_props()
                    .into_iter()
                    .find(|prop| prop.key_str() == "facing")
                    .map(pumpkin_data::Property::value_str)
            })
            .unwrap_or("north");
        let powered = block
            .properties(state)
            .is_some_and(|p| p.to_props().contains(&pumpkin_data::Property::Powered(true)));
        let next = set_props(
            lc_block,
            lc_block.default_state.id,
            &[
                ("facing", facing),
                ("has_book", "true"),
                ("powered", bool_str(powered)),
            ],
        );
        let items = read_controller_items_from_stack(item);
        world.set_block_state(&location, next, BlockFlags::NOTIFY_ALL);
        if let Some(be) = lectern_at(&world, &location) {
            be.set_items(&world, items);
        }
        if player.gamemode.load() != pumpkin_util::GameMode::Creative {
            item.decrement(1);
        }
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// C2S `create:linked_controller_input` (`LinkedControllerInputPacket`).
pub fn handle_linked_controller_input(player: &Player, mut data: &[u8]) {
    let Ok(count) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(len) = usize::try_from(count) else {
        return;
    };
    if len > 16 {
        return;
    }
    let mut buttons = Vec::with_capacity(len);
    for _ in 0..len {
        let Ok(b) = data.get_i32_be() else {
            return;
        };
        if (0..6).contains(&b) {
            buttons.push(b as usize);
        }
    }
    let Ok(press) = data.get_bool() else {
        return;
    };
    let Ok(has_lectern) = data.get_bool() else {
        return;
    };
    let lectern_pos = if has_lectern {
        let Ok(raw) = data.get_i64_be() else {
            return;
        };
        Some(BlockPos::from_i64(raw))
    } else {
        None
    };

    if press && player.gamemode.load() == pumpkin_util::GameMode::Spectator {
        return;
    }
    let world = player.world();
    let mut freqs = Vec::with_capacity(buttons.len());
    if let Some(lpos) = lectern_pos {
        let Some(be) = lectern_at(&world, &lpos) else {
            return;
        };
        if !be.is_used_by(player) {
            return;
        }
        for b in buttons {
            if let Some(f) = be.button_freq(b) {
                freqs.push(f);
            }
        }
        receive_manual_press(&world, lpos, player.gameprofile.id, &freqs, press);
    } else {
        let held = player.inventory.held_item();
        let stack = if is_item(&held, LINKED_CONTROLLER) {
            held
        } else {
            let off = player.inventory.off_hand_item();
            if is_item(&off, LINKED_CONTROLLER) {
                off
            } else {
                return;
            }
        };
        let items = read_controller_items_from_stack(&stack);
        for b in buttons {
            freqs.push(FrequencyPair::from_stacks(&items[b * 2], &items[b * 2 + 1]));
        }
        let ppos = BlockPos::floored_v(player.get_entity().pos.load());
        receive_manual_press(&world, ppos, player.gameprofile.id, &freqs, press);
    }
}

/// C2S `create:linked_controller_bind` (`LinkedControllerBindPacket`).
pub fn handle_linked_controller_bind(player: &Player, mut data: &[u8]) {
    if player.gamemode.load() == pumpkin_util::GameMode::Spectator {
        return;
    }
    let Ok(button) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(link_pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    if !(0..6).contains(&button) {
        return;
    }
    let world = player.world();
    let Some(link) = link_at(&world, &link_pos) else {
        return;
    };
    let (first, last) = link.frequency_stacks();
    let slot = player.inventory.get_selected_slot() as usize;
    let held = player.inventory.held_item();
    if !is_item(&held, LINKED_CONTROLLER) {
        return;
    }
    let mut updated = held;
    let mut items = read_controller_items_from_stack(&updated);
    items[(button as usize) * 2] = first;
    items[(button as usize) * 2 + 1] = last;
    write_controller_items_to_stack(&mut updated, &items);
    player.inventory.set_stack(slot, updated);
}

/// C2S `create:linked_controller_use_lectern` (`LinkedControllerStopLecternPacket`).
pub fn handle_linked_controller_stop_lectern(player: &Player, mut data: &[u8]) {
    let Ok(lectern_pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let world = player.world();
    if let Some(be) = lectern_at(&world, &lectern_pos) {
        be.try_stop_using(&world, player);
    }
}

/// Registers the wireless link blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(RedstoneLinkBlock);
    blocks.register(LecternControllerBlock);
}

/// Factory helpers for `create:redstone_link` and `create:lectern_controller`.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        REDSTONE_LINK => Some(Arc::new(RedstoneLinkBlockEntity::new(position))),
        LECTERN_CONTROLLER => Some(Arc::new(LecternControllerBlockEntity::new(position))),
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
        REDSTONE_LINK => Some(Arc::new(RedstoneLinkBlockEntity::read(nbt, position))),
        LECTERN_CONTROLLER => Some(Arc::new(LecternControllerBlockEntity::read(nbt, position))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequency_key_distinguishes_items_and_empty() {
        let iron = ItemStack::new(1, &Item::IRON_INGOT);
        let gold = ItemStack::new(1, &Item::GOLD_INGOT);
        assert_ne!(
            FrequencyKey::from_stack(&iron),
            FrequencyKey::from_stack(&gold)
        );
        assert_eq!(
            FrequencyKey::from_stack(ItemStack::EMPTY),
            FrequencyKey::EMPTY
        );
        assert_eq!(
            FrequencyPair::from_stacks(&iron, &gold),
            FrequencyPair::from_stacks(&iron.copy_with_count(64), &gold)
        );
    }
}
