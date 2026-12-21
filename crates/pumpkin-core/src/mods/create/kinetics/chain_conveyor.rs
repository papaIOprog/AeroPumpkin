//! Create's chain conveyor (`create:chain_conveyor`) and its routing table,
//! ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.chainConveyor`.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockId, BlockState};
use pumpkin_inventory::inventory::Inventory;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::{GameMode, Hand};
use uuid::Uuid;

use super::belt::{read_block_pos, write_block_pos};
use super::blocks::count_down;
use super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, PathComputationType, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::logistics::frogport;
use crate::mods::create::logistics::inventory;
use crate::mods::create::logistics::package;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::packets::read_block_pos as read_wire_block_pos;
use crate::mods::packets::{write_count, write_uuid};
use crate::net::ClientPlatform;
use crate::server::Server;
use crate::world::World;

pub const CHAIN_CONVEYOR: &str = "create:chain_conveyor";

/// Create's `AllPackets.CHAIN_CONVEYOR_CONNECT` (C2S).
pub const CHAIN_CONVEYOR_CONNECT: &str = "create:chain_conveyor_connect";
/// Create's `AllPackets.CHAIN_PACKAGE_INTERACTION` (C2S).
pub const CHAIN_PACKAGE_INTERACTION: &str = "create:chain_package_interaction";
/// Create's `AllPackets.CHAIN_CONVEYOR_RIDING` (C2S): a player hanging on a
/// chain speaks up, or lets go.
pub const CHAIN_CONVEYOR_RIDING: &str = "create:chain_conveyor_riding";
/// Create's `AllPackets.CLIENTBOUND_CHAIN_CONVEYOR` (S2C): who hangs on a
/// chain, for the other players' hanging pose.
pub const CLIENTBOUND_CHAIN_CONVEYOR: &str = "create:clientbound_chain_conveyor";

/// `ServerChainConveyorHandler`: the players hanging on a chain, each for
/// the ticks left before it has to speak up again.
static HANGING_PLAYERS: LazyLock<Mutex<HashMap<Uuid, i32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static RIDING_TICKS: AtomicI32 = AtomicI32::new(0);
/// The set changed since it was last sent.
static RIDING_DIRTY: AtomicBool = AtomicBool::new(false);
/// `ServerChainConveyorHandler.handleTTLPacket`.
const RIDING_TTL: i32 = 20;
/// `ServerChainConveyorHandler.tick`: the set goes round every so often.
const RIDING_SYNC_INTERVAL: i32 = 10;

/// `CStress.setImpact(1)` on `AllBlocks.CHAIN_CONVEYOR`.
const STRESS_IMPACT: f32 = 1.0;
/// `CKinetics.maxChainConveyorLength` default (32 blocks).
pub const MAX_CHAIN_LENGTH: i32 = 32;
/// `CLogistics.chainConveyorCapacity` default (20 packages).
const CHAIN_CAPACITY: usize = 20;
/// `ChainConveyorRoutingTable` timeouts.
const ENTRY_TIMEOUT: i32 = 100;
const PORT_ENTRY_TIMEOUT: i32 = 20;

static NEXT_PACKAGE_NET_ID: AtomicI32 = AtomicI32::new(1);

/// `ChainConveyorBlockEntity.ConnectionStats`.
#[derive(Debug, Clone, Copy)]
pub struct ConnectionStats {
    pub tangent_angle: f32,
    pub chain_length: f32,
    pub start: Vector3<f64>,
    pub end: Vector3<f64>,
}

/// `ChainConveyorBlockEntity.ConnectedPort`.
#[derive(Debug, Clone)]
pub struct ConnectedPort {
    pub chain_position: f32,
    pub connection: Option<BlockPos>,
    pub filter: String,
}

/// `ChainConveyorPackage`.
#[derive(Clone)]
pub struct ChainConveyorPackage {
    pub chain_position: f32,
    pub item: ItemStack,
    pub net_id: i32,
    pub just_flipped: bool,
    pub world_position: Option<Vector3<f64>>,
}

impl ChainConveyorPackage {
    #[must_use]
    pub fn new(chain_position: f32, item: ItemStack) -> Self {
        Self {
            chain_position,
            item,
            net_id: NEXT_PACKAGE_NET_ID.fetch_add(1, Ordering::Relaxed),
            just_flipped: false,
            world_position: None,
        }
    }

    fn write_nbt(&self, client_packet: bool) -> NbtCompound {
        let mut tag = NbtCompound::new();
        tag.put_float("Position", self.chain_position);
        let mut item_nbt = NbtCompound::new();
        if !self.item.is_empty() {
            self.item.write_item_stack(&mut item_nbt);
        }
        tag.put_compound("Item", item_nbt);
        if client_packet {
            tag.put_int("NetID", self.net_id);
        }
        tag
    }

    fn read_nbt(tag: &NbtCompound) -> Self {
        let pos = tag.get_float("Position").unwrap_or(0.0);
        let item = tag
            .get_compound("Item")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        // `ChainConveyorPackage.read`: disk saves omit `NetID` so each loaded
        // package gets a fresh runtime id rather than colliding across restarts.
        let net_id = NEXT_PACKAGE_NET_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            chain_position: pos,
            item,
            net_id,
            just_flipped: false,
            world_position: None,
        }
    }
}

/// `ChainConveyorRoutingTable.RoutingTableEntry`.
#[derive(Clone)]
struct RoutingEntry {
    port: String,
    distance: i32,
    next_connection: BlockPos,
    timeout: i32,
    end_of_route: bool,
}

impl RoutingEntry {
    fn copy_for_neighbour(&self, connection: BlockPos) -> Self {
        Self {
            port: self.port.clone(),
            distance: self.distance + 1,
            next_connection: negate_pos(connection),
            timeout: ENTRY_TIMEOUT,
            end_of_route: false,
        }
    }
}

/// `ChainConveyorRoutingTable`: distance-vector routing across connected chain
/// conveyors so packages exit toward the nearest matching frogport.
#[derive(Default)]
pub struct RoutingTable {
    entries_by_distance: Vec<RoutingEntry>,
    last_update: i32,
    changed: bool,
}

impl RoutingTable {
    fn tick(&mut self) {
        for entry in &mut self.entries_by_distance {
            entry.timeout -= 1;
        }
        let before = self.entries_by_distance.len();
        self.entries_by_distance.retain(|entry| entry.timeout > 0);
        if self.entries_by_distance.len() != before {
            self.changed = true;
        }
        self.last_update += 1;
    }

    const fn should_advertise(&self) -> bool {
        self.changed || self.last_update > ENTRY_TIMEOUT - 20
    }

    pub fn receive_port_info(&mut self, filter: &str, connection: BlockPos) {
        self.insert(RoutingEntry {
            port: filter.to_owned(),
            distance: if filter == "*" { 1000 } else { 0 },
            next_connection: connection,
            timeout: PORT_ENTRY_TIMEOUT,
            end_of_route: true,
        });
    }

    pub fn remove_local_port(&mut self, filter: &str) {
        let before = self.entries_by_distance.len();
        self.entries_by_distance
            .retain(|entry| !(entry.end_of_route && entry.port == filter));
        if self.entries_by_distance.len() != before {
            self.changed = true;
        }
    }

    #[must_use]
    fn get_exit_for(&self, box_stack: &ItemStack) -> BlockPos {
        for entry in &self.entries_by_distance {
            if package::match_package_address(box_stack, &entry.port) {
                return entry.next_connection;
            }
        }
        BlockPos::ZERO
    }

    fn advertise_to(&self, connection: BlockPos, other: &mut Self) {
        let back = negate_pos(connection);
        for entry in &self.entries_by_distance {
            if entry.end_of_route || entry.next_connection != connection {
                other.insert(entry.copy_for_neighbour(connection));
            }
        }
        other.entries_by_distance.retain(|entry| {
            !(entry.timeout < ENTRY_TIMEOUT && !entry.end_of_route && entry.next_connection == back)
        });
    }

    fn insert(&mut self, entry: RoutingEntry) {
        let mut target_index = 0;
        for (i, other) in self.entries_by_distance.iter_mut().enumerate() {
            if other.distance > entry.distance {
                break;
            }
            if other.port == entry.port {
                if other.distance == entry.distance
                    && other.next_connection == entry.next_connection
                {
                    other.timeout = ENTRY_TIMEOUT;
                }
                return;
            }
            target_index = i + 1;
        }
        self.entries_by_distance.insert(target_index, entry);
        self.changed = true;
    }
}

/// Right-handed rotation around Y matching `VecHelper.rotate(vec, deg, Axis.Y)`.
fn rotate_y(vec: Vector3<f64>, deg: f32) -> Vector3<f64> {
    let rad = f64::from(deg).to_radians();
    let (sin, cos) = rad.sin_cos();
    Vector3::new(vec.x * cos + vec.z * sin, vec.y, vec.z * cos - vec.x * sin)
}

#[must_use]
pub fn wrap_angle(angle: f32) -> f32 {
    let a = angle % 360.0;
    if a < 0.0 { a + 360.0 } else { a }
}

/// `AngleHelper.getShortestAngleDiff(current, target)`.
#[must_use]
pub fn shortest_angle_diff(current: f32, target: f32) -> f32 {
    ((((target - current) % 360.0) + 540.0) % 360.0) - 180.0
}

const fn sign_i32(value: f32) -> i32 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

#[must_use]
pub const fn negate_pos(pos: BlockPos) -> BlockPos {
    BlockPos::new(-pos.0.x, -pos.0.y, -pos.0.z)
}

#[must_use]
pub const fn add_pos(a: BlockPos, b: BlockPos) -> BlockPos {
    BlockPos::new(a.0.x + b.0.x, a.0.y + b.0.y, a.0.z + b.0.z)
}

#[must_use]
pub const fn sub_pos(a: BlockPos, b: BlockPos) -> BlockPos {
    BlockPos::new(a.0.x - b.0.x, a.0.y - b.0.y, a.0.z - b.0.z)
}

/// `ChainConveyorBlockEntity.getChainCost`.
#[must_use]
pub fn chain_cost(offset: BlockPos) -> usize {
    let len = (f64::from(offset.0.x).powi(2)
        + f64::from(offset.0.y).powi(2)
        + f64::from(offset.0.z).powi(2))
    .sqrt();
    ((len / 2.5).round() as usize).max(1)
}

fn calc_connection_stats(
    world_pos: BlockPos,
    connection: BlockPos,
    reversed: bool,
) -> ConnectionStats {
    let off_branch = 35.0f32;
    let direction = (connection.0.x as f32)
        .atan2(connection.0.z as f32)
        .to_degrees();
    let sign = if reversed { -1.0 } else { 1.0 };
    let angle = wrap_angle(direction - off_branch * sign);
    let opposite_angle = wrap_angle(angle + 180.0 + 2.0 * off_branch * sign);

    let start_base = Vector3::new(
        f64::from(world_pos.0.x) + 0.5,
        f64::from(world_pos.0.y) + 6.0 / 16.0,
        f64::from(world_pos.0.z) + 0.5,
    );
    let start_off = rotate_y(Vector3::new(0.0, 0.0, 1.25), angle);
    let start = Vector3::new(
        start_base.x + start_off.x,
        start_base.y + start_off.y,
        start_base.z + start_off.z,
    );

    let end_pos = add_pos(world_pos, connection);
    let end_base = Vector3::new(
        f64::from(end_pos.0.x) + 0.5,
        f64::from(end_pos.0.y) + 6.0 / 16.0,
        f64::from(end_pos.0.z) + 0.5,
    );
    let end_off = rotate_y(Vector3::new(0.0, 0.0, 1.25), opposite_angle);
    let end = Vector3::new(
        end_base.x + end_off.x,
        end_base.y + end_off.y,
        end_base.z + end_off.z,
    );

    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let dz = end.z - start.z;
    let length = (dx * dx + dy * dy + dz * dz).sqrt() as f32;
    ConnectionStats {
        tangent_angle: angle,
        chain_length: length,
        start,
        end,
    }
}

fn loop_threshold_crossed(chain_pos: f32, prev_pos: f32, off_branch: f32, reversed: bool) -> bool {
    let sign1 = sign_i32(shortest_angle_diff(off_branch, prev_pos));
    let sign2 = sign_i32(shortest_angle_diff(off_branch, chain_pos));
    let not_crossed = (sign1 >= sign2 && !reversed) || (sign1 <= sign2 && reversed);
    !not_crossed
}

#[derive(Default)]
struct ConveyorState {
    connections: HashSet<BlockPos>,
    connection_stats: Option<HashMap<BlockPos, ConnectionStats>>,
    loop_ports: HashMap<BlockPos, ConnectedPort>,
    travel_ports: HashMap<BlockPos, ConnectedPort>,
    routing: RoutingTable,
    looping_packages: Vec<ChainConveyorPackage>,
    travelling_packages: HashMap<BlockPos, Vec<ChainConveyorPackage>>,
    reversed: bool,
    cancel_drops: bool,
    check_invalid: bool,
    destroy_effect: Option<BlockPos>,
}

/// Create's `ChainConveyorBlockEntity`.
pub struct ChainConveyorBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<ConveyorState>,
    changed: AtomicBool,
}

impl ChainConveyorBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            state: Mutex::new(ConveyorState {
                check_invalid: true,
                ..ConveyorState::default()
            }),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut state = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = nbt.get_list("Connections") {
            for tag in list {
                if let NbtTag::IntArray(coords) = tag
                    && let [x, y, z] = coords[..]
                {
                    state.connections.insert(BlockPos::new(x, y, z));
                }
            }
        }
        if let Some(list) = nbt.get_list("TravellingPackages") {
            for tag in list {
                if let NbtTag::Compound(entry) = tag
                    && let Some(target) = read_block_pos(entry, "Target")
                {
                    let mut pkgs = Vec::new();
                    if let Some(pkg_list) = entry.get_list("Packages") {
                        for pkg_tag in pkg_list {
                            if let NbtTag::Compound(pkg_nbt) = pkg_tag {
                                pkgs.push(ChainConveyorPackage::read_nbt(pkg_nbt));
                            }
                        }
                    }
                    state.travelling_packages.insert(target, pkgs);
                }
            }
        }
        if let Some(list) = nbt.get_list("LoopingPackages") {
            for tag in list {
                if let NbtTag::Compound(pkg_nbt) = tag {
                    state
                        .looping_packages
                        .push(ChainConveyorPackage::read_nbt(pkg_nbt));
                }
            }
        }
        state.connection_stats = None;
        state.reversed = be.speed() < 0.0;
        drop(state);
        be
    }

    #[must_use]
    pub fn speed(&self) -> f32 {
        let data = self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if data.over_stressed { 0.0 } else { data.speed }
    }

    /// World positions of every chain conveyor connected to this one.
    #[must_use]
    pub(in crate::mods::create) fn connected_positions(&self) -> Vec<BlockPos> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .connections
            .iter()
            .map(|offset| add_pos(self.position, *offset))
            .collect()
    }

    /// Whether `other_world_pos` is directly connected by a chain.
    #[must_use]
    pub(in crate::mods::create) fn is_connected_to(&self, other_world_pos: BlockPos) -> bool {
        let rel = sub_pos(other_world_pos, self.position);
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connections
            .contains(&rel)
    }

    #[must_use]
    pub fn has_connection(&self, connection: BlockPos) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connections
            .contains(&connection)
    }

    #[must_use]
    pub fn can_accept_more_packages(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.looping_packages.len() + state.travelling_packages.len() < CHAIN_CAPACITY
    }

    #[must_use]
    pub fn can_accept_more_from_other(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .looping_packages
            .len()
            < CHAIN_CAPACITY
    }

    #[must_use]
    pub fn can_accept_packages_for(&self, world: &World, connection: Option<BlockPos>) -> bool {
        let Some(connection) = connection else {
            return self.can_accept_more_packages();
        };
        if !self.has_connection(connection) {
            return false;
        }
        let target_pos = add_pos(self.position, connection);
        conveyor_at(world, &target_pos).is_some_and(|other| other.can_accept_more_packages())
    }

    pub fn add_looping_package(&self, world: &Arc<World>, pkg: ChainConveyorPackage) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .looping_packages
            .push(pkg);
        self.sync(world);
        true
    }

    pub fn add_travelling_package(
        &self,
        world: &Arc<World>,
        pkg: ChainConveyorPackage,
        connection: BlockPos,
    ) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.connections.contains(&connection) {
            return false;
        }
        state
            .travelling_packages
            .entry(connection)
            .or_default()
            .push(pkg);
        drop(state);
        self.sync(world);
        true
    }

    /// Registers a frogport on either the wheel loop or an outgoing chain.
    pub fn register_port(
        &self,
        port_offset: BlockPos,
        chain_position: f32,
        connection: Option<BlockPos>,
        filter: &str,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(conn) = connection
            && !state.connections.contains(&conn)
        {
            return;
        }
        state
            .routing
            .receive_port_info(filter, connection.unwrap_or(BlockPos::ZERO));
        let entry = ConnectedPort {
            chain_position,
            connection,
            filter: filter.to_owned(),
        };
        if connection.is_none() {
            state.loop_ports.insert(port_offset, entry);
        } else {
            state.travel_ports.insert(port_offset, entry);
        }
    }

    pub fn deregister_port(&self, port_offset: BlockPos, filter: Option<&str>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.loop_ports.remove(&port_offset);
        state.travel_ports.remove(&port_offset);
        if let Some(filter) = filter {
            state.routing.remove_local_port(filter);
        }
    }

    /// `ChainConveyorBlockEntity.getConnectionStats` for one connection.
    #[must_use]
    pub fn connection_stats(&self, connection: BlockPos) -> Option<ConnectionStats> {
        let speed = self.speed();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.prepare_stats_locked(&mut state, speed);
        state
            .connection_stats
            .as_ref()
            .and_then(|map| map.get(&connection).copied())
    }

    /// `ChainConveyorBlockEntity.getPackagePosition`.
    #[must_use]
    pub fn package_position(
        &self,
        chain_pos: f32,
        travel_target: Option<BlockPos>,
    ) -> Vector3<f64> {
        let Some(target) = travel_target else {
            let rotated = rotate_y(Vector3::new(0.0, 6.0 / 16.0, 0.875), chain_pos);
            return Vector3::new(
                f64::from(self.position.0.x) + 0.5 + rotated.x,
                f64::from(self.position.0.y) + rotated.y,
                f64::from(self.position.0.z) + 0.5 + rotated.z,
            );
        };
        let Some(stats) = self.connection_stats(target) else {
            return Vector3::default();
        };
        let dx = stats.end.x - stats.start.x;
        let dy = stats.end.y - stats.start.y;
        let dz = stats.end.z - stats.start.z;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        if len <= 1e-6 {
            return stats.start;
        }
        let t = f64::from(chain_pos.min(stats.chain_length)) / len;
        Vector3::new(
            stats.start.x + dx * t,
            stats.start.y + dy * t,
            stats.start.z + dz * t,
        )
    }

    fn prepare_stats_locked(&self, state: &mut ConveyorState, speed: f32) {
        if speed != 0.0 && state.reversed != (speed < 0.0) {
            state.reversed = speed < 0.0;
            state.connection_stats = None;
        }
        if state.connection_stats.is_none() {
            let reversed = state.reversed;
            let mut stats = HashMap::with_capacity(state.connections.len());
            for &conn in &state.connections {
                stats.insert(conn, calc_connection_stats(self.position, conn, reversed));
            }
            state.connection_stats = Some(stats);
        }
    }

    pub fn add_connection_to(&self, world: &Arc<World>, target: BlockPos) -> bool {
        let local = sub_pos(target, self.position);
        let speed = self.speed();
        let added = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let inserted = state.connections.insert(local);
            if inserted {
                let reversed = state.reversed || speed < 0.0;
                state
                    .connection_stats
                    .get_or_insert_with(HashMap::new)
                    .insert(local, calc_connection_stats(self.position, local, reversed));
            }
            inserted
        };
        if added {
            self.sync(world);
        }
        kinetics::reset(world, &self.position);
        added
    }

    pub fn remove_connection_to(&self, world: &Arc<World>, target: BlockPos) -> bool {
        let local = sub_pos(target, self.position);
        let dropped = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.connections.remove(&local) {
                return false;
            }
            if let Some(stats) = state.connection_stats.as_mut() {
                stats.remove(&local);
            }
            state.travelling_packages.remove(&local).unwrap_or_default()
        };
        for pkg in dropped {
            self.drop_package(world, &pkg);
        }
        self.sync(world);
        kinetics::reset(world, &self.position);
        true
    }

    fn drop_package(&self, world: &Arc<World>, pkg: &ChainConveyorPackage) {
        if pkg.item.is_empty() {
            return;
        }
        let pos = pkg
            .world_position
            .unwrap_or_else(|| self.position.to_centered_f64());
        let drop_pos = Vector3::new(pos.x, pos.y - 0.5, pos.z);
        world.drop_stack_at(drop_pos, Vector3::default(), pkg.item.clone());
    }

    /// Whether any looping package on this conveyor satisfies `pred`
    /// (for `SmartObserverBlockEntity`).
    #[must_use]
    pub(in crate::mods::create) fn has_matching_package(
        &self,
        mut pred: impl FnMut(&ItemStack) -> bool,
    ) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .looping_packages
            .iter()
            .any(|pkg| !pkg.item.is_empty() && pred(&pkg.item))
    }

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    fn remove_invalid_connections(&self, world: &Arc<World>) {
        let connections: Vec<BlockPos> = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connections
            .iter()
            .copied()
            .collect();
        let mut to_remove = Vec::new();
        for offset in connections {
            let target = add_pos(self.position, offset);
            if !world.level.is_chunk_loaded(&target.chunk_position()) {
                continue;
            }
            let valid = conveyor_at(world, &target)
                .is_some_and(|other| other.has_connection(negate_pos(offset)));
            if !valid {
                to_remove.push(offset);
            }
        }
        if !to_remove.is_empty() {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for offset in to_remove {
                state.connections.remove(&offset);
                if let Some(stats) = state.connection_stats.as_mut() {
                    stats.remove(&offset);
                }
            }
            drop(state);
            self.sync(world);
        }
    }
}

impl KineticEntity for ChainConveyorBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl ChainConveyorBlockEntity {
    fn write_data(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if client_packet && let Some(effect) = state.destroy_effect.take() {
            write_block_pos(effect, "DestroyEffect", nbt);
        }
        let connections: Vec<NbtTag> = state
            .connections
            .iter()
            .map(|pos| NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]))
            .collect();
        nbt.put_list("Connections", connections);

        let travelling: Vec<NbtTag> = state
            .travelling_packages
            .iter()
            .map(|(target, pkgs)| {
                let mut entry = NbtCompound::new();
                write_block_pos(*target, "Target", &mut entry);
                let list = pkgs
                    .iter()
                    .map(|pkg| NbtTag::Compound(pkg.write_nbt(client_packet)))
                    .collect();
                entry.put_list("Packages", list);
                NbtTag::Compound(entry)
            })
            .collect();
        nbt.put_list("TravellingPackages", travelling);

        let looping: Vec<NbtTag> = state
            .looping_packages
            .iter()
            .map(|pkg| NbtTag::Compound(pkg.write_nbt(client_packet)))
            .collect();
        nbt.put_list("LoopingPackages", looping);
    }
}

impl BlockEntity for ChainConveyorBlockEntity {
    #[expect(clippy::too_many_lines)]
    fn tick(&self, world: &Arc<World>) {
        if count_down(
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

        let check_invalid = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut state.check_invalid, false)
        };
        if check_invalid {
            self.remove_invalid_connections(world);
        }

        let speed_rpm = self.speed();
        let speed = speed_rpm / 360.0;
        let radius = 1.5f32;
        let distance_per_tick = speed.abs();
        let degrees_per_tick = (speed / (std::f32::consts::PI * radius)) * 360.0;

        // Tick routing table and advertise to connected conveyors.
        let advertise_list: Option<(Vec<BlockPos>, Vec<RoutingEntry>)> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.routing.tick();
            state.routing.should_advertise().then(|| {
                let conns: Vec<BlockPos> = state.connections.iter().copied().collect();
                let entries = state.routing.entries_by_distance.clone();
                state.routing.changed = false;
                state.routing.last_update = 0;
                (conns, entries)
            })
        };
        if let Some((conns, entries)) = advertise_list {
            let snapshot = RoutingTable {
                entries_by_distance: entries,
                last_update: 0,
                changed: false,
            };
            for offset in conns {
                if let Some(other) = conveyor_at(world, &add_pos(self.position, offset)) {
                    let mut other_state = other
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    snapshot.advertise_to(offset, &mut other_state.routing);
                }
            }
        }

        if speed == 0.0 {
            return;
        }

        // Prepare stats & handle reversal flipping travelling packages to the opposite conveyor.
        let (flipped_transfers, reversed) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev_rev = state.reversed;
            self.prepare_stats_locked(&mut state, speed_rpm);
            let mut transfers = Vec::new();
            if prev_rev != state.reversed {
                for (&offset, pkgs) in &mut state.travelling_packages {
                    let len = (f64::from(offset.0.x).powi(2)
                        + f64::from(offset.0.y).powi(2)
                        + f64::from(offset.0.z).powi(2))
                    .sqrt() as f32
                        - 22.0 / 16.0;
                    let mut kept = Vec::new();
                    for mut pkg in std::mem::take(pkgs) {
                        if pkg.just_flipped {
                            kept.push(pkg);
                        } else {
                            pkg.just_flipped = true;
                            pkg.chain_position = (len - pkg.chain_position).max(0.0);
                            transfers.push((offset, pkg));
                        }
                    }
                    *pkgs = kept;
                }
            }
            (transfers, state.reversed)
        };
        if !flipped_transfers.is_empty() {
            for (offset, pkg) in flipped_transfers {
                if let Some(other) = conveyor_at(world, &add_pos(self.position, offset)) {
                    other.add_travelling_package(world, pkg, negate_pos(offset));
                }
            }
            self.sync(world);
        }

        // Advance travelling packages.
        let mut notify = false;
        let mut handoffs_to_other: Vec<(BlockPos, ChainConveyorPackage)> = Vec::new();
        let mut anticipate_ports: Vec<BlockPos> = Vec::new();
        let mut export_candidates: Vec<(BlockPos, BlockPos, usize)> = Vec::new();

        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stats_map = state.connection_stats.clone().unwrap_or_default();
            let travel_ports: Vec<(BlockPos, ConnectedPort)> = state
                .travel_ports
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect();

            for (&target, pkgs) in &mut state.travelling_packages {
                let Some(&stats) = stats_map.get(&target) else {
                    continue;
                };
                let mut i = 0;
                while i < pkgs.len() {
                    let pkg = &mut pkgs[i];
                    pkg.just_flipped = false;
                    let prev_pos = pkg.chain_position;
                    pkg.chain_position =
                        (pkg.chain_position + distance_per_tick).min(stats.chain_length);
                    let anticipate_pos =
                        (pkg.chain_position + distance_per_tick * 4.0).min(stats.chain_length);
                    pkg.world_position = Some(lerp_stats(&stats, pkg.chain_position));

                    let mut handled_by_port = false;
                    for (port_offset, port) in &travel_ports {
                        if prev_pos > port.chain_position || port.connection != Some(target) {
                            continue;
                        }
                        let not_yet = pkg.chain_position < port.chain_position;
                        if not_yet && anticipate_pos < port.chain_position {
                            continue;
                        }
                        if !package::match_package_address(&pkg.item, &port.filter) {
                            continue;
                        }
                        if not_yet {
                            anticipate_ports.push(*port_offset);
                            continue;
                        }
                        export_candidates.push((*port_offset, target, i));
                        handled_by_port = true;
                        break;
                    }

                    if !handled_by_port && pkg.chain_position >= stats.chain_length {
                        let mut transferred = pkgs.remove(i);
                        transferred.chain_position = wrap_angle(
                            stats.tangent_angle + 180.0 + 70.0 * if reversed { -1.0 } else { 1.0 },
                        );
                        handoffs_to_other.push((target, transferred));
                        notify = true;
                        continue;
                    }
                    i += 1;
                }
            }
        }

        for port_offset in anticipate_ports {
            frogport::notify_anticipate(world, &add_pos(self.position, port_offset));
        }

        // Export travelling packages whose frogport is ready (reverse index order so removals stay valid).
        export_candidates.sort_by_key(|c| std::cmp::Reverse(c.2));
        for (port_offset, target, idx) in export_candidates {
            let item = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state
                    .travelling_packages
                    .get(&target)
                    .and_then(|pkgs| pkgs.get(idx))
                    .map(|p| p.item.clone())
            };
            let Some(item) = item else {
                continue;
            };
            if frogport::export_from_chain(world, &add_pos(self.position, port_offset), item) {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(pkgs) = state.travelling_packages.get_mut(&target)
                    && idx < pkgs.len()
                {
                    pkgs.remove(idx);
                    notify = true;
                }
            }
        }

        for (target, pkg) in handoffs_to_other {
            if let Some(other) = conveyor_at(world, &add_pos(self.position, target)) {
                other.add_looping_package(world, pkg);
            } else {
                self.drop_package(world, &pkg);
            }
        }

        // Advance looping packages.
        let mut loop_anticipate: Vec<BlockPos> = Vec::new();
        let mut loop_exports: Vec<(BlockPos, usize)> = Vec::new();
        let mut branch_candidates: Vec<(BlockPos, usize)> = Vec::new();

        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stats_map = state.connection_stats.clone().unwrap_or_default();
            let connections: Vec<BlockPos> = state.connections.iter().copied().collect();
            let loop_ports: Vec<(BlockPos, ConnectedPort)> = state
                .loop_ports
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect();

            let state = &mut *state;
            for (idx, pkg) in state.looping_packages.iter_mut().enumerate() {
                pkg.just_flipped = false;
                let prev_pos = pkg.chain_position;
                pkg.chain_position = wrap_angle(pkg.chain_position + degrees_per_tick);
                let anticipate_pos = wrap_angle(pkg.chain_position + degrees_per_tick * 4.0);
                let rotated = rotate_y(Vector3::new(0.0, 6.0 / 16.0, 0.875), pkg.chain_position);
                pkg.world_position = Some(Vector3::new(
                    f64::from(self.position.0.x) + 0.5 + rotated.x,
                    f64::from(self.position.0.y) + rotated.y,
                    f64::from(self.position.0.z) + 0.5 + rotated.z,
                ));

                let mut matched_port = false;
                for (port_offset, port) in &loop_ports {
                    let not_yet = !loop_threshold_crossed(
                        pkg.chain_position,
                        prev_pos,
                        port.chain_position,
                        reversed,
                    );
                    if not_yet
                        && !loop_threshold_crossed(
                            anticipate_pos,
                            prev_pos,
                            port.chain_position,
                            reversed,
                        )
                    {
                        continue;
                    }
                    if !package::match_package_address(&pkg.item, &port.filter) {
                        continue;
                    }
                    if not_yet {
                        loop_anticipate.push(*port_offset);
                        continue;
                    }
                    loop_exports.push((*port_offset, idx));
                    matched_port = true;
                    break;
                }
                if matched_port {
                    continue;
                }

                let desired_exit = state.routing.get_exit_for(&pkg.item);
                for &conn in &connections {
                    if conn != desired_exit {
                        continue;
                    }
                    let Some(&stats) = stats_map.get(&conn) else {
                        continue;
                    };
                    if loop_threshold_crossed(
                        pkg.chain_position,
                        prev_pos,
                        stats.tangent_angle,
                        reversed,
                    ) {
                        branch_candidates.push((conn, idx));
                        break;
                    }
                }
            }
        }

        for port_offset in loop_anticipate {
            frogport::notify_anticipate(world, &add_pos(self.position, port_offset));
        }

        // Apply loop exports and branches in reverse index order.
        let mut actions: Vec<(usize, Option<BlockPos>, Option<BlockPos>)> = Vec::new();
        for (port_offset, idx) in loop_exports {
            actions.push((idx, Some(port_offset), None));
        }
        for (conn, idx) in branch_candidates {
            actions.push((idx, None, Some(conn)));
        }
        actions.sort_by_key(|a| std::cmp::Reverse(a.0));

        for (idx, port_offset, branch_conn) in actions {
            if let Some(port_offset) = port_offset {
                let item = {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.looping_packages.get(idx).map(|p| p.item.clone())
                };
                if let Some(item) = item
                    && frogport::export_from_chain(
                        world,
                        &add_pos(self.position, port_offset),
                        item,
                    )
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if idx < state.looping_packages.len() {
                        state.looping_packages.remove(idx);
                        notify = true;
                    }
                }
            } else if let Some(conn) = branch_conn {
                let other_can_accept = conveyor_at(world, &add_pos(self.position, conn))
                    .is_none_or(|other| other.can_accept_more_from_other());
                if !other_can_accept {
                    continue;
                }
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if idx < state.looping_packages.len() {
                    let mut pkg = state.looping_packages.remove(idx);
                    pkg.chain_position = 0.0;
                    state.travelling_packages.entry(conn).or_default().push(pkg);
                    notify = true;
                }
            }
        }

        if notify {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        CHAIN_CONVEYOR
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_data(&mut nbt, true);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = Arc::clone(&self) as Arc<dyn BlockEntity>;
        kinetics::removed(world, &entity);
        let (connections, cancel_drops, looping, travelling) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                std::mem::take(&mut state.connections),
                state.cancel_drops,
                std::mem::take(&mut state.looping_packages),
                std::mem::take(&mut state.travelling_packages),
            )
        };
        let at = position.to_centered_f64();
        for offset in connections {
            if !cancel_drops {
                let mut cost = chain_cost(offset);
                while cost > 0 {
                    let drop_count = cost.min(64) as u8;
                    world.drop_stack_at(
                        at,
                        Vector3::default(),
                        ItemStack::new(drop_count, &Item::CHAIN),
                    );
                    cost -= usize::from(drop_count);
                }
            }
            if let Some(other) = conveyor_at(world, &add_pos(*position, offset)) {
                other.remove_connection_to(world, *position);
            }
        }
        for pkg in looping {
            self.drop_package(world, &pkg);
        }
        for pkgs in travelling.into_values() {
            for pkg in pkgs {
                self.drop_package(world, &pkg);
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn lerp_stats(stats: &ConnectionStats, chain_pos: f32) -> Vector3<f64> {
    let dx = stats.end.x - stats.start.x;
    let dy = stats.end.y - stats.start.y;
    let dz = stats.end.z - stats.start.z;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len <= 1e-6 {
        return stats.start;
    }
    let t = f64::from(chain_pos.min(stats.chain_length)) / len;
    Vector3::new(
        stats.start.x + dx * t,
        stats.start.y + dy * t,
        stats.start.z + dz * t,
    )
}

/// The chain conveyor block entity at `position`.
#[must_use]
pub fn conveyor_at(world: &World, position: &BlockPos) -> Option<Arc<ChainConveyorBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `ChainConveyorBlockEntity.getChainsFromInventory`.
fn take_chains_from_player(
    player: &Player,
    chain_item_id: u16,
    cost: usize,
    simulate: bool,
) -> bool {
    let inventory = player.inventory();
    let selected = inventory.get_selected_slot() as usize;
    let mut found = 0usize;

    // Order matches Create: non-selected main slots, selected slot, offhand.
    let mut order = Vec::with_capacity(PlayerInventory::MAIN_SIZE + 1);
    for slot in 0..PlayerInventory::MAIN_SIZE {
        if slot != selected {
            order.push((slot, false));
        }
    }
    order.push((selected, false));
    order.push((PlayerInventory::OFF_HAND_SLOT, true));

    for (slot, is_offhand) in order {
        let stack = if is_offhand {
            inventory.off_hand_item()
        } else {
            inventory.get_stack(slot)
        };
        if stack.is_empty() || stack.item.id != chain_item_id {
            continue;
        }
        if found >= cost {
            break;
        }
        let count = usize::from(stack.item_count);
        if !simulate {
            let take = (cost - found).min(count) as u8;
            let remaining = stack.copy_with_count(stack.item_count - take);
            if is_offhand {
                inventory.set_stack_in_hand(Hand::Left, remaining.clone());
            } else {
                inventory.set_stack(slot, remaining.clone());
            }
            player.sync_hand_slot(slot, remaining);
        }
        found += count;
    }
    found >= cost
}

/// Decodes `ChainConveyorConnectionPacket` (`create:chain_conveyor_connect`).
#[must_use]
pub fn decode_connect_packet(data: &[u8]) -> Option<(BlockPos, BlockPos, ItemStack, bool)> {
    let pos = read_wire_block_pos(data, 0)?;
    let target_pos = read_wire_block_pos(data, 8)?;
    let mut rest = data.get(16..)?;
    let chain = ItemStackSerializer::read(&mut rest).ok()?.to_stack();
    let (&connect, _) = rest.split_first()?;
    Some((pos, target_pos, chain, connect != 0))
}

/// `ChainConveyorConnectionPacket.applySettings`: connects or disconnects two
/// chain conveyors with chains.
pub fn handle_connect_packet(player: &Arc<Player>, data: &[u8]) {
    let Some((pos, target_pos, chain, connect)) = decode_connect_packet(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    let max_reach = f64::from(MAX_CHAIN_LENGTH + 16);
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.level.is_chunk_loaded(&target_pos.chunk_position())
        || !world.block_within_reach(player, &pos, max_reach)
    {
        return;
    }
    let diff = sub_pos(target_pos, pos);
    let dist_sq =
        i64::from(diff.0.x).pow(2) + i64::from(diff.0.y).pow(2) + i64::from(diff.0.z).pow(2);
    let max_dist = i64::from(MAX_CHAIN_LENGTH + 1);
    if dist_sq == 0 || dist_sq > max_dist * max_dist {
        return;
    }
    let (Some(be), Some(other)) = (conveyor_at(&world, &pos), conveyor_at(&world, &target_pos))
    else {
        return;
    };

    let creative = player.gamemode.load() == GameMode::Creative;
    let cost = chain_cost(diff);
    if connect && !creative {
        let chain_id = if chain.is_empty() {
            Item::CHAIN.id
        } else {
            chain.item.id
        };
        if !take_chains_from_player(player, chain_id, cost, true) {
            return;
        }
        take_chains_from_player(player, chain_id, cost, false);
    }

    if !connect {
        if !creative {
            let mut refund = cost;
            while refund > 0 {
                let count = refund.min(64) as u8;
                offer_or_drop_stack(player.as_ref(), ItemStack::new(count, &Item::CHAIN));
                refund -= usize::from(count);
            }
        }
        be.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .destroy_effect = Some(diff);
        world.play_sound_fine(
            Sound::BlockChainBreak,
            SoundCategory::Blocks,
            &player.get_entity().pos.load(),
            1.0,
            1.0,
        );
    }

    if connect {
        if !other.add_connection_to(&world, pos) {
            return;
        }
        if !be.add_connection_to(&world, target_pos) {
            other.remove_connection_to(&world, pos);
        }
    } else {
        other.remove_connection_to(&world, pos);
        be.remove_connection_to(&world, target_pos);
    }
}

/// Decodes `ChainPackageInteractionPacket` (`create:chain_package_interaction`).
#[must_use]
pub fn decode_package_interaction(data: &[u8]) -> Option<(BlockPos, Option<BlockPos>, f32, bool)> {
    let pos = read_wire_block_pos(data, 0)?;
    let mut rest = data.get(8..)?;
    let (&has_conn, after) = rest.split_first()?;
    rest = after;
    let connection = if has_conn != 0 {
        let c = read_wire_block_pos(rest, 0)?;
        rest = rest.get(8..)?;
        (c != BlockPos::ZERO).then_some(c)
    } else {
        None
    };
    let chain_pos = f32::from_be_bytes(rest.get(0..4)?.try_into().ok()?);
    let removing = *rest.get(4)? != 0;
    Some((pos, connection, chain_pos, removing))
}

/// `ChainPackageInteractionPacket.applySettings`: lets a player place a held
/// package onto a chain or pluck one off it.
pub fn handle_package_interaction(player: &Arc<Player>, data: &[u8]) {
    let Some((pos, connection, chain_pos, removing)) = decode_package_interaction(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    let max_reach = f64::from(MAX_CHAIN_LENGTH + 16);
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, max_reach)
    {
        return;
    }
    let Some(be) = conveyor_at(&world, &pos) else {
        return;
    };

    let inventory = player.inventory();
    let selected = inventory.get_selected_slot() as usize;

    if removing {
        let taken = {
            let mut state = be
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let list = match connection {
                None => Some(&mut state.looping_packages),
                Some(conn) => state.travelling_packages.get_mut(&conn),
            };
            let Some(list) = list else {
                return;
            };
            if list.is_empty() {
                return;
            }
            let Some(best_idx) = list
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let da = if connection.is_none() {
                        shortest_angle_diff(a.chain_position, chain_pos).abs()
                    } else {
                        (a.chain_position - chain_pos).abs()
                    };
                    let db = if connection.is_none() {
                        shortest_angle_diff(b.chain_position, chain_pos).abs()
                    } else {
                        (b.chain_position - chain_pos).abs()
                    };
                    da.total_cmp(&db)
                })
                .map(|(i, _)| i)
            else {
                return;
            };
            list.remove(best_idx).item
        };
        if inventory.held_item().is_empty() {
            inventory.set_stack_in_hand(Hand::Right, taken.clone());
            player.sync_hand_slot(selected, taken);
        } else {
            offer_or_drop_stack(player.as_ref(), taken);
        }
        be.sync(&world);
    } else {
        let held = inventory.held_item();
        if !package::is_package(&held) || !be.can_accept_packages_for(&world, connection) {
            return;
        }
        let placed = held.copy_with_count(1);
        if player.gamemode.load() != GameMode::Creative {
            let mut rest = held;
            rest.decrement(1);
            inventory.set_stack_in_hand(Hand::Right, rest.clone());
            player.sync_hand_slot(selected, rest);
        }
        let pkg = ChainConveyorPackage::new(chain_pos, placed);
        match connection {
            None => {
                be.add_looping_package(&world, pkg);
            }
            Some(conn) => {
                be.add_travelling_package(&world, pkg, conn);
            }
        }
    }
}

/// Decodes `ServerboundChainConveyorRidingPacket`: the conveyor the player
/// hangs on, and whether they let go.
#[must_use]
pub fn decode_riding_packet(data: &[u8]) -> Option<(BlockPos, bool)> {
    let pos = read_wire_block_pos(data, 0)?;
    let stop = *data.get(8)? != 0;
    Some((pos, stop))
}

/// `ServerboundChainConveyorRidingPacket.applySettings`: hanging on a chain
/// is not falling, and the player is noted as hanging, or as let go.
///
/// The client moves the hanging player itself; the server only keeps the
/// list the other clients draw the hanging pose from.
pub fn handle_riding_packet(player: &Arc<Player>, data: &[u8]) {
    let Some((pos, stop)) = decode_riding_packet(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, f64::from(MAX_CHAIN_LENGTH * 2))
        || conveyor_at(&world, &pos).is_none()
    {
        return;
    }
    player.living_entity.fall_distance.store(0.0);
    keep_hanging(player, stop);
}

/// `ServerChainConveyorHandler.handleTTLPacket` and `handleStopRidingPacket`:
/// the player is noted as hanging, or as let go. Ropes' riding packets come
/// here too, wherever the rope is.
pub fn keep_hanging(player: &Arc<Player>, stop: bool) {
    let mut hanging = HANGING_PLAYERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = if stop {
        hanging.remove(&player.gameprofile.id).is_some()
    } else {
        let before = hanging.len();
        hanging.insert(player.gameprofile.id, RIDING_TTL);
        hanging.len() != before
    };
    if changed {
        RIDING_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// `ClientboundChainConveyorRidingPacket`: a count, then the players.
fn write_hanging_players(buf: &mut Vec<u8>, ids: &[Uuid]) {
    let _ = write_count(buf, ids.len());
    for id in ids {
        write_uuid(buf, *id);
    }
}

/// `ServerChainConveyorHandler.tick`: players that stopped speaking up let
/// go, and the hanging set goes round when it changed or every so often.
pub fn tick_riding(server: &Arc<Server>) {
    let ticks = RIDING_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    let dirty = RIDING_DIRTY.swap(false, Ordering::Relaxed);
    let mut hanging = HANGING_PLAYERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = hanging.len();
    hanging.retain(|_, ttl| {
        *ttl -= 1;
        *ttl > 0
    });
    // Create re-sends the list every so often even unchanged; an empty list
    // is not worth repeating.
    let periodic = ticks % RIDING_SYNC_INTERVAL == 0 && !hanging.is_empty();
    if !dirty && before == hanging.len() && !periodic {
        return;
    }
    let ids: Vec<Uuid> = hanging.keys().copied().collect();
    drop(hanging);
    let mut body = Vec::new();
    write_hanging_players(&mut body, &ids);
    let packet = CCustomPayload::new(CLIENTBOUND_CHAIN_CONVEYOR, &body);
    for world in server.worlds.load().iter() {
        for player in world.players.load().iter() {
            if let ClientPlatform::Java(client) = &*player.client
                && client.has_mod_channel(CLIENTBOUND_CHAIN_CONVEYOR)
                && let Ok(bytes) = client.serialize_packet(&packet)
            {
                client.try_enqueue_packet(bytes);
            }
        }
    }
}

/// Create's `ChainConveyorBlock`.
pub struct ChainConveyorBlock;

impl BlockMetadata for ChainConveyorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CHAIN_CONVEYOR])
    }
}

impl BlockBehaviour for ChainConveyorBlock {
    /// `getStateForPlacement`: refuses placement within a 3x3 horizontal
    /// footprint of another chain conveyor.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        for dx in -1..=1 {
            for dz in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let check = BlockPos::new(
                    args.position.0.x + dx,
                    args.position.0.y,
                    args.position.0.z + dz,
                );
                if Block::from_state_id(args.block_accessor.get_block_state(&check).id).name
                    == CHAIN_CONVEYOR
                {
                    return false;
                }
            }
        }
        true
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking()
                && args.player.may_build()
                && let Some(be) = conveyor_at(args.world, args.position)
            {
                let connections: Vec<BlockPos> = {
                    let mut state = be
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.cancel_drops = true;
                    state.connections.iter().copied().collect()
                };
                if args.player.gamemode.load() != GameMode::Creative {
                    for offset in connections {
                        let mut cost = chain_cost(offset);
                        while cost > 0 {
                            let count = cost.min(64) as u8;
                            offer_or_drop_stack(
                                args.player.as_ref(),
                                ItemStack::new(count, &Item::CHAIN),
                            );
                            cost -= usize::from(count);
                        }
                    }
                }
            }
            return wrench::use_on(&args);
        }
        if args.item_stack.item.id == Item::CHAIN.id
            || is_item(args.item_stack, frogport::PACKAGE_FROGPORT)
        {
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_table_prefers_shortest_hop_and_wildcard_fallback() {
        let mut table = RoutingTable::default();
        let east = BlockPos::new(8, 0, 0);
        let west = BlockPos::new(-8, 0, 0);
        table.receive_port_info("*", west);
        table.receive_port_info("home", east);

        let mut remote = RoutingTable::default();
        table.advertise_to(BlockPos::new(0, 0, 10), &mut remote);

        // `remote` learned "home" at distance 1 via (0,0,-10) and "*" at distance 1001.
        assert_eq!(remote.entries_by_distance.len(), 2);
        assert_eq!(remote.entries_by_distance[0].port, "home");
        assert_eq!(remote.entries_by_distance[0].distance, 1);
        assert_eq!(
            remote.entries_by_distance[0].next_connection,
            BlockPos::new(0, 0, -10)
        );
        assert_eq!(remote.entries_by_distance[1].port, "*");
        assert_eq!(remote.entries_by_distance[1].distance, 1001);
    }

    #[test]
    fn loop_threshold_detects_crossing_both_directions() {
        assert!(loop_threshold_crossed(95.0, 85.0, 90.0, false));
        assert!(!loop_threshold_crossed(85.0, 75.0, 90.0, false));
        assert!(loop_threshold_crossed(5.0, 355.0, 0.0, false));
        assert!(loop_threshold_crossed(85.0, 95.0, 90.0, true));
        assert!(loop_threshold_crossed(355.0, 5.0, 0.0, true));
    }

    #[test]
    fn riding_packets_follow_create_stream_codecs() {
        let pos = BlockPos::new(12, -3, 77);
        let mut data = Vec::new();
        assert!(crate::mods::packets::write_block_pos(&mut data, pos).is_ok());
        data.push(1);
        assert_eq!(decode_riding_packet(&data), Some((pos, true)));
        assert_eq!(decode_riding_packet(&data[..8]), None);

        let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(0x0102_0304_0506_0708));
        let mut buf = Vec::new();
        write_hanging_players(&mut buf, &[first, second]);
        let mut expected = vec![2];
        expected.extend_from_slice(&first.into_bytes());
        expected.extend_from_slice(&second.into_bytes());
        assert_eq!(buf, expected);
    }
}
