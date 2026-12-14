//! Create's stock link (`create:stock_link`) and stock network, ported from
//! Create 6.0.10 (MIT).
//!
//! Covers `PackagerLinkBlock`, `PackagerLinkBlockEntity`
//! (`create:packager_link`), `LogisticallyLinkedBehaviour`,
//! `LogisticsManager`, `InventorySummary` and network ownership.
//! `C:` is `com.simibubi.create.content.logistics.packagerLink`.

use std::any::Any;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::BlockEntityDataImpl;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, BlockStateId, HorizontalFacingExt, mods,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::nbt_compress::{read_gzip_compound_tag, write_gzip_compound_tag};
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CBlockUpdate, CCustomPayload};
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_util::{GameMode, Hand};
use pumpkin_world::chunk::format::anvil::WORLD_DATA_VERSION;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::inventory;
use super::package::BigItemStack;
use super::packager::{self, PackagerBlockEntity};
use super::stock_ticker;
use crate::block::blocks::redstone::get_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnPlaceArgs, PathComputationType,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, is_replaceable, set_props};
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::direction_name;
use crate::net::ClientPlatform;
use crate::world::World;

pub const STOCK_LINK: &str = "create:stock_link";
pub const PACKAGER_LINK_BE: &str = "create:packager_link";

/// Create's `AllPackets.PACKAGER_LINK_EFFECT` (S2C `WiFiEffectPacket`).
pub const PACKAGER_LINK_EFFECT: &str = "create:packager_link_effect";
/// Create's `AllPackets.LOGISTICS_STOCK_RESPONSE` (S2C): the stock of a network.
pub const LOGISTICS_STOCK_RESPONSE: &str = "create:logistics_stock_response";

/// `InventorySummary.divideAndSendTo`: stacks per response packet.
const STOCKS_PER_PACKET: usize = 100;
/// `LogisticsManager.performPackageRequests`: boxes per broadcast and packager.
pub(super) const MAX_BOXES_PER_BROADCAST: usize = 100;

/// `LogisticallyLinkedBehaviour.RequestType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestType {
    Restock,
    Redstone,
    Player,
}

/// `InventorySummary`: item counts across the inventories of a network.
#[derive(Clone, Default)]
pub struct InventorySummary {
    items: Vec<BigItemStack>,
    /// How many stock links contributed.
    pub contributing_links: i32,
}

impl InventorySummary {
    /// `add`: stacks of the same item and components are counted together.
    pub fn add(&mut self, stack: &ItemStack, count: i32) {
        if count == 0 || stack.is_empty() {
            return;
        }
        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|entry| entry.stack.are_items_and_components_equal(stack))
        {
            if existing.count < BigItemStack::INF {
                existing.count = existing.count.saturating_add(count).min(BigItemStack::INF);
            }
            return;
        }
        let sample = if stack.item_count > stack.get_max_stack_size() {
            stack.copy_with_count(1)
        } else {
            stack.clone()
        };
        self.items.push(BigItemStack::new(sample, count));
    }

    pub fn add_summary(&mut self, other: &Self) {
        for entry in &other.items {
            self.add(&entry.stack, entry.count);
        }
    }

    #[must_use]
    pub fn get_count_of(&self, stack: &ItemStack) -> i32 {
        self.items
            .iter()
            .find(|entry| entry.stack.are_items_and_components_equal(stack))
            .map_or(0, |entry| entry.count)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// `getStacks`: in the order they were added.
    #[must_use]
    pub fn stacks(&self) -> Vec<BigItemStack> {
        self.items.clone()
    }

    /// `getStacksByCount`: the largest counts first.
    #[must_use]
    pub fn stacks_by_count(&self) -> Vec<BigItemStack> {
        let mut sorted = self.items.clone();
        sorted.sort_by_key(|entry| std::cmp::Reverse(entry.count));
        sorted
    }

    /// `divideAndSendTo`: `create:logistics_stock_response` packets of 100
    /// stacks, the last flagged.
    pub fn divide_and_send_to(&self, player: &Player, pos: BlockPos) {
        let stacks = self.stacks_by_count();
        if stacks.is_empty() {
            send_stock_response(player, true, pos, &[]);
            return;
        }
        let chunks: Vec<&[BigItemStack]> = stacks.chunks(STOCKS_PER_PACKET).collect();
        let last = chunks.len() - 1;
        for (index, chunk) in chunks.into_iter().enumerate() {
            send_stock_response(player, index == last, pos, chunk);
        }
    }
}

/// `LogisticalStockResponsePacket` (`CatnipStreamCodecBuilders.list`): a flag,
/// the ticker's position, then `VarInt(len)` stacks, each an optional stack
/// and a `VarInt` count.
fn send_stock_response(player: &Player, last_packet: bool, pos: BlockPos, items: &[BigItemStack]) {
    let mut buf = Vec::new();
    if buf.write_bool(last_packet).is_err()
        || buf.write_slice(&pos.as_long().to_be_bytes()).is_err()
        || buf.put_var_int(&VarInt::from(items.len() as i32)).is_err()
    {
        return;
    }
    for entry in items {
        if ItemStackSerializer(Cow::Borrowed(&entry.stack))
            .write(&mut buf)
            .is_err()
            || buf.put_var_int(&VarInt(entry.count)).is_err()
        {
            return;
        }
    }
    let packet = CCustomPayload::new(LOGISTICS_STOCK_RESPONSE, &buf);
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(LOGISTICS_STOCK_RESPONSE)
        && let Ok(bytes) = client.serialize_packet(&packet)
    {
        client.try_enqueue_packet(bytes);
    }
}

/// `WiFiEffectPacket.send`: the stock link's pulse for players within 32 blocks.
pub fn send_wifi_effect(world: &World, pos: BlockPos) {
    let body = pos.as_long().to_be_bytes();
    let packet = CCustomPayload::new(PACKAGER_LINK_EFFECT, &body);
    let center = pos.to_centered_f64();
    for player in world.players.load().iter() {
        let at = player.get_entity().pos.load();
        let distance_sq =
            (at.x - center.x).powi(2) + (at.y - center.y).powi(2) + (at.z - center.z).powi(2);
        if distance_sq > 32.0 * 32.0 {
            continue;
        }
        if let ClientPlatform::Java(client) = &*player.client
            && client.has_mod_channel(PACKAGER_LINK_EFFECT)
            && let Ok(bytes) = client.serialize_packet(&packet)
        {
            client.try_enqueue_packet(bytes);
        }
    }
}

/// `PackagingRequest`: what one packager is asked to send, and where its
/// package lies in the order.
pub struct PackagingRequest {
    pub item: ItemStack,
    /// `count`: what is still to send.
    pub count: i32,
    pub address: String,
    /// `linkIndex`: which stock link of the order this is.
    pub link_index: i32,
    /// `finalLink`: shared by the requests of the order's last link.
    pub is_final_link: Arc<AtomicBool>,
    /// `packageCounter`: the package's number within its link.
    pub package_counter: Arc<AtomicI32>,
    pub order_id: i32,
    /// `context`: the whole order, for the first package only.
    pub context: Option<NbtCompound>,
}

// ---------------------------------------------------------------------------
// The stock network (`GlobalLogisticsManager` + `LogisticsManager`).
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Network {
    owner: Option<Uuid>,
    locked: bool,
    /// `LogisticsNetwork.totalLinks`: every global link position persisted in
    /// `data/create_logistics.dat`.
    total_links: HashSet<(String, BlockPos)>,
    /// `LogisticsNetwork.panelPromises`: preserved verbatim on round-trip.
    promises: Option<NbtCompound>,
    /// Loaded stock links currently active in memory (power < 15).
    links: HashMap<(String, BlockPos), Weak<PackagerLinkBlockEntity>>,
}

static NETWORKS: OnceLock<Mutex<HashMap<Uuid, Network>>> = OnceLock::new();
static NETWORKS_DIRTY: AtomicBool = AtomicBool::new(false);

fn networks() -> &'static Mutex<HashMap<Uuid, Network>> {
    NETWORKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dim_key(world: &World) -> String {
    world.dimension.minecraft_name.to_owned()
}

fn saved_data_path(level_root: &Path) -> PathBuf {
    level_root.join("data").join("create_logistics.dat")
}

/// `LogisticsNetworkSavedData.load`: reads `<world>/data/create_logistics.dat`
/// when the overworld loads.
pub fn load_saved_data(level_root: &Path) {
    let path = saved_data_path(level_root);
    let mut loaded = HashMap::new();
    if path.exists()
        && let Ok(file) = File::open(&path)
        && let Ok(root) = read_gzip_compound_tag(file)
    {
        let data = root.get_compound("data").unwrap_or(&root);
        read_networks_nbt(data, &mut loaded);
    }
    *networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded;
    NETWORKS_DIRTY.store(false, Ordering::Relaxed);
}

/// `LogisticsNetworkSavedData.save`: writes `<world>/data/create_logistics.dat`
/// in Java Create 6.0.10's exact gzip NBT layout when dirty (or already present).
pub fn save_saved_data(level_root: &Path) {
    let path = saved_data_path(level_root);
    let dirty = NETWORKS_DIRTY.swap(false, Ordering::Relaxed);
    let inner = {
        let map = networks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !dirty && (!path.exists() || map.is_empty()) {
            return;
        }
        write_networks_nbt(&map)
    };
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
        return;
    }
    let mut root = NbtCompound::new();
    root.put_int("DataVersion", WORLD_DATA_VERSION);
    root.put_compound("data", inner);
    if let Ok(file) = File::create(&path) {
        if let Err(err) = write_gzip_compound_tag(root, file) {
            tracing::error!("Failed to write {}: {err}", path.display());
            NETWORKS_DIRTY.store(true, Ordering::Relaxed);
        }
    } else {
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
    }
}

fn write_networks_nbt(map: &HashMap<Uuid, Network>) -> NbtCompound {
    let list: Vec<NbtTag> = map
        .iter()
        .map(|(id, network)| {
            let mut tag = NbtCompound::new();
            tag.put_uuid("Id", *id);
            let promises = network.promises.clone().unwrap_or_else(|| {
                let mut empty = NbtCompound::new();
                empty.put_list("List", Vec::new());
                empty
            });
            tag.put_compound("Promises", promises);
            let links: Vec<NbtTag> = network
                .total_links
                .iter()
                .map(|(dim, pos)| {
                    let mut entry = NbtCompound::new();
                    inventory::write_block_pos(&mut entry, "Pos", *pos);
                    if dim != Dimension::OVERWORLD.minecraft_name {
                        entry.put_string("Dim", dim.clone());
                    }
                    NbtTag::Compound(entry)
                })
                .collect();
            tag.put_list("Links", links);
            if let Some(owner) = network.owner {
                tag.put_uuid("Owner", owner);
            }
            tag.put_bool("Locked", network.locked);
            NbtTag::Compound(tag)
        })
        .collect();
    let mut out = NbtCompound::new();
    out.put_list("LogisticsNetworks", list);
    out
}

fn read_networks_nbt(data: &NbtCompound, out: &mut HashMap<Uuid, Network>) {
    for tag in data.get_list("LogisticsNetworks").unwrap_or(&[]) {
        let Some(c) = tag.extract_compound() else {
            continue;
        };
        let Some(id) = c.get_uuid("Id") else {
            continue;
        };
        let mut total_links = HashSet::new();
        for link_tag in c.get_list("Links").unwrap_or(&[]) {
            let Some(link_c) = link_tag.extract_compound() else {
                continue;
            };
            let Some(pos) = inventory::read_block_pos(link_c, "Pos") else {
                continue;
            };
            let dim = link_c
                .get_string("Dim")
                .unwrap_or(Dimension::OVERWORLD.minecraft_name)
                .to_owned();
            total_links.insert((dim, pos));
        }
        out.insert(
            id,
            Network {
                owner: c.get_uuid("Owner"),
                locked: c.get_bool("Locked").unwrap_or(false),
                total_links,
                promises: c.get_compound("Promises").cloned(),
                links: HashMap::new(),
            },
        );
    }
}

/// `linkAdded` + `keepAlive`: records the link in the network and marks it live.
fn register_link(
    freq_id: Uuid,
    dim: String,
    pos: BlockPos,
    link: &Arc<PackagerLinkBlockEntity>,
    owner: Option<Uuid>,
) {
    let mut map = networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let network = map.entry(freq_id).or_default();
    let key = (dim, pos);
    if network.total_links.insert(key.clone()) {
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
    }
    if network.owner.is_none() && owner.is_some() {
        network.owner = owner;
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
    }
    network.links.insert(key, Arc::downgrade(link));
}

/// `LogisticallyLinkedBehaviour.remove`: takes a power-15 link out of live
/// routing without forgetting it from `total_links` or erasing network locks.
fn deactivate_link(freq_id: Uuid, dim: &str, pos: BlockPos) {
    let mut map = networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(network) = map.get_mut(&freq_id) {
        network.links.remove(&(dim.to_owned(), pos));
    }
}

/// `GlobalLogisticsManager.linkRemoved`: forgets a broken link; a network
/// with no links left anywhere is removed.
fn remove_link(freq_id: Uuid, dim: &str, pos: BlockPos) {
    let mut map = networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(network) = map.get_mut(&freq_id) else {
        return;
    };
    let key = (dim.to_owned(), pos);
    network.links.remove(&key);
    if network.total_links.remove(&key) {
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
    }
    if network.total_links.is_empty() {
        map.remove(&freq_id);
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// `mayInteract`: the owner may lock a network to everyone else.
#[must_use]
pub fn may_interact(freq_id: Uuid, player: &Player) -> bool {
    let map = networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.get(&freq_id).is_none_or(|network| {
        !network.locked
            || network
                .owner
                .is_none_or(|owner| owner == player.gameprofile.id)
    })
}

/// `mayAdministrate`.
#[must_use]
pub fn may_administrate(freq_id: Uuid, player: &Player) -> bool {
    let map = networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.get(&freq_id).is_none_or(|network| {
        network
            .owner
            .is_none_or(|owner| owner == player.gameprofile.id)
    })
}

/// `isLockable`.
#[must_use]
pub fn is_lockable(freq_id: Uuid) -> bool {
    networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&freq_id)
}

/// `isLocked`.
#[must_use]
pub fn is_locked(freq_id: Uuid) -> bool {
    networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&freq_id)
        .is_some_and(|network| network.locked)
}

/// `StockKeeperLockPacket`.
pub fn set_locked(freq_id: Uuid, locked: bool) {
    if let Some(network) = networks()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(&freq_id)
        && network.locked != locked
    {
        network.locked = locked;
        NETWORKS_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// `LogisticallyLinkedBehaviour.getAllPresent`: the network's stock links
/// that are loaded and not switched off by full redstone power, lowest power
/// first when `sort_by_priority`.
fn live_links(
    world: &World,
    freq_id: Uuid,
    sort_by_priority: bool,
) -> Vec<Arc<PackagerLinkBlockEntity>> {
    let world_dim = world.dimension.minecraft_name;
    let candidates: Vec<Arc<PackagerLinkBlockEntity>> = {
        let mut map = networks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(network) = map.get_mut(&freq_id) else {
            return Vec::new();
        };
        network
            .links
            .iter()
            .filter_map(|((dim, pos), link)| {
                if dim != world_dim {
                    return None;
                }
                let link = link.upgrade()?;
                (world.level.is_chunk_loaded(&pos.chunk_position())
                    && link_at(world, pos).is_some_and(|live| Arc::ptr_eq(&live, &link)))
                .then_some(link)
            })
            .collect()
    };
    let mut live: Vec<Arc<PackagerLinkBlockEntity>> = candidates
        .into_iter()
        .filter(|link| link.redstone_power.load(Ordering::Relaxed) < 15)
        .collect();
    if sort_by_priority {
        live.sort_by_key(|link| link.redstone_power.load(Ordering::Relaxed));
    }
    live
}

/// `LogisticsManager.createSummaryOfNetwork`: the stock of every inventory
/// the network's stock links are on.
#[must_use]
pub fn summary_of_network(world: &Arc<World>, freq_id: Uuid) -> InventorySummary {
    let mut summary = InventorySummary::default();
    let mut inventories = HashSet::new();
    for link in live_links(world, freq_id, false) {
        let Some(packager) = link.packager(world) else {
            continue;
        };
        let inventory = packager.target_inventory_key(world);
        if inventory.is_some_and(|key| !inventories.insert(key)) {
            continue;
        }
        summary.contributing_links += 1;
        summary.add_summary(&packager.get_available_items(world));
    }
    summary
}

/// `LogisticsManager.broadcastPackageRequest`: shares an order out among the
/// network's packagers, each inventory once, and makes their packages.
/// Whether any could be made.
pub fn broadcast_package_request(
    world: &Arc<World>,
    freq_id: Uuid,
    req_type: RequestType,
    ordered_stacks: &[BigItemStack],
    order_context: Option<NbtCompound>,
    address: &str,
) -> bool {
    let stacks: Vec<&BigItemStack> = ordered_stacks
        .iter()
        .filter(|entry| !entry.stack.is_empty() && entry.count > 0)
        .collect();
    if stacks.is_empty() {
        return false;
    }

    // One stock link per inventory, the first by priority.
    let mut inventories = HashSet::new();
    let mut available: Vec<(Arc<PackagerLinkBlockEntity>, Arc<PackagerBlockEntity>)> = Vec::new();
    for link in live_links(world, freq_id, true) {
        let Some(packager) = link.packager(world) else {
            continue;
        };
        if let Some(key) = packager.target_inventory_key(world)
            && !inventories.insert(key)
        {
            continue;
        }
        available.push((link, packager));
    }

    let order_id = rand::random::<i32>();
    let mut context = order_context;
    let mut used_links: Vec<BlockPos> = Vec::new();
    // `finalLinkTracker`: the flag of whichever link the order is on.
    let mut final_link_tracker = Arc::new(AtomicBool::new(false));
    let mut remaining_stock: HashMap<BlockPos, InventorySummary> = HashMap::new();
    let mut per_packager: HashMap<BlockPos, (Arc<PackagerBlockEntity>, Vec<PackagingRequest>)> =
        HashMap::new();

    for (entry_index, entry) in stacks.iter().enumerate() {
        let mut remaining = entry.count;
        let final_entry = entry_index == stacks.len() - 1;
        for (link, packager) in &available {
            let link_pos = link.position;
            let stock = remaining_stock
                .entry(link_pos)
                .or_insert_with(|| packager.get_available_items(world));
            let available_count = stock.get_count_of(&entry.stack);
            if available_count == 0 {
                continue;
            }
            let to_withdraw = remaining.min(available_count);
            stock.add(&entry.stack, -to_withdraw);

            let used_index = used_links.iter().position(|pos| *pos == link_pos);
            let link_index = used_index.unwrap_or(used_links.len()) as i32;
            let is_final_link = if link_index == used_links.len() as i32 - 1 {
                Arc::clone(&final_link_tracker)
            } else {
                Arc::new(AtomicBool::new(false))
            };
            let request = PackagingRequest {
                item: entry.stack.clone(),
                count: to_withdraw,
                address: address.to_owned(),
                link_index,
                is_final_link: Arc::clone(&is_final_link),
                package_counter: Arc::new(AtomicI32::new(0)),
                order_id,
                context: context.clone(),
            };
            per_packager
                .entry(packager.get_position())
                .or_insert_with(|| (Arc::clone(packager), Vec::new()))
                .1
                .push(request);

            if used_index.is_none() {
                // The whole order travels with the first package only.
                context = None;
                used_links.push(link_pos);
                final_link_tracker = is_final_link;
            }
            remaining -= to_withdraw;
            if remaining > 0 {
                continue;
            }
            if final_entry {
                final_link_tracker.store(true, Ordering::Relaxed);
            }
            break;
        }
    }

    for (packager, _) in per_packager.values() {
        if packager.is_too_busy_for(req_type) {
            return false;
        }
    }
    for (packager, requests) in per_packager.into_values() {
        if !requests.is_empty() {
            packager.flash_link(world);
        }
        let mut requests = requests;
        packager.attempt_to_send_requests(world, &mut requests);
    }
    true
}

// ---------------------------------------------------------------------------
// Stock Link (`PackagerLinkBlock` / `PackagerLinkBlockEntity`).
// ---------------------------------------------------------------------------

/// `PackagerLinkBlock.getConnectedDirection`: the face the stock link points
/// away from its packager: up from the floor, down from the ceiling, its
/// `facing` on a wall.
#[must_use]
pub fn connected_direction(state: BlockStateId) -> Option<BlockDirection> {
    if Block::from_state_id(state).name != STOCK_LINK {
        return None;
    }
    match mods::state_prop(state, "face") {
        Some("floor") => Some(BlockDirection::Up),
        Some("ceiling") => Some(BlockDirection::Down),
        Some("wall") => {
            mods::state_prop(state, "facing").and_then(crate::mods::create::contraption::direction)
        }
        _ => None,
    }
}

/// `PackagerLinkBlock.getPower`: the strongest signal of every side but the
/// one the stock link is mounted on.
fn stock_link_power(world: &World, pos: &BlockPos, state: BlockStateId) -> u8 {
    let Some(connected) = connected_direction(state) else {
        return 0;
    };
    let mut power = 0;
    for dir in BlockDirection::all() {
        if dir.opposite() == connected {
            continue;
        }
        let neighbor = pos.offset(dir.to_offset());
        let (block, neighbor_state) = world.get_block_and_state(&neighbor);
        power = power.max(get_redstone_power(
            block,
            neighbor_state,
            world,
            &neighbor,
            dir,
        ));
    }
    power
}

/// Create's `PackagerLinkBlockEntity`: a packager's socket in a stock network.
pub struct PackagerLinkBlockEntity {
    position: BlockPos,
    freq_id: Mutex<Uuid>,
    redstone_power: AtomicI32,
    added_globally: AtomicBool,
    initialized: AtomicBool,
    placed_by: Mutex<Option<Uuid>>,
    changed: AtomicBool,
    keep_alive: AtomicI32,
}

impl PackagerLinkBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            freq_id: Mutex::new(Uuid::new_v4()),
            redstone_power: AtomicI32::new(0),
            added_globally: AtomicBool::new(false),
            initialized: AtomicBool::new(false),
            placed_by: Mutex::new(None),
            changed: AtomicBool::new(false),
            keep_alive: AtomicI32::new(KEEP_ALIVE_TICKS - 1),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        if let Some(uuid) = nbt.get_uuid("Freq") {
            *be.freq_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = uuid;
        }
        be.redstone_power
            .store(nbt.get_int("Power").unwrap_or(0), Ordering::Relaxed);
        be.added_globally
            .store(nbt.get_bool("Added").unwrap_or(false), Ordering::Relaxed);
        *be.placed_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt.get_uuid("PlacedBy");
        be
    }

    #[must_use]
    pub fn freq_id(&self) -> Uuid {
        *self
            .freq_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `initialize` + `setPlacedBy`: joins the network its item was tuned to,
    /// its placer owning the network.
    pub fn set_freq_and_owner(&self, freq: Uuid, owner: Option<Uuid>) {
        *self
            .freq_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = freq;
        *self
            .placed_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = owner;
        self.added_globally.store(true, Ordering::Relaxed);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `redstonePowerChanged`: a stock link with full power leaves live
    /// routing; any other stays known as a live link.
    fn power_changed(&self, world: &Arc<World>, power: i32) {
        self.redstone_power.store(power, Ordering::Relaxed);
        self.changed.store(true, Ordering::Relaxed);
        if power >= 15 {
            deactivate_link(
                self.freq_id(),
                world.dimension.minecraft_name,
                self.position,
            );
            return;
        }
        let Some(this) = link_at(world, &self.position) else {
            return;
        };
        let owner = *self
            .placed_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.added_globally.store(true, Ordering::Relaxed);
        register_link(self.freq_id(), dim_key(world), self.position, &this, owner);
    }

    /// `getPackager`: the packager this stock link is mounted on, while it is
    /// not switched off; a re-packager has no stock to share.
    #[must_use]
    pub fn packager(&self, world: &World) -> Option<Arc<PackagerBlockEntity>> {
        if self.redstone_power.load(Ordering::Relaxed) >= 15 {
            return None;
        }
        let source = self.position.offset(
            connected_direction(world.get_block_state_id(&self.position))?
                .opposite()
                .to_offset(),
        );
        let packager = packager::packager_at(world, &source)?;
        (!packager.is_repackager()).then_some(packager)
    }

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl BlockEntity for PackagerLinkBlockEntity {
    /// `PackagerLinkBlockEntity.initialize` + `LogisticallyLinkedBehaviour.lazyTick`
    /// (`keepAlive`): joins its network again after load and follows its signal.
    fn tick(&self, world: &Arc<World>) {
        if !self.initialized.swap(true, Ordering::Relaxed)
            && let Some(packager) = self.packager(world)
        {
            packager.recheck_if_links_present(world);
        }
        let next = self.keep_alive.fetch_add(1, Ordering::Relaxed) + 1;
        if next < KEEP_ALIVE_TICKS {
            return;
        }
        self.keep_alive.store(0, Ordering::Relaxed);
        let power = i32::from(stock_link_power(
            world,
            &self.position,
            world.get_block_state_id(&self.position),
        ));
        if power != self.redstone_power.load(Ordering::Relaxed) {
            self.power_changed(world, power);
        } else if power < 15
            && let Some(this) = link_at(world, &self.position)
        {
            let owner = *self
                .placed_by
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.added_globally.store(true, Ordering::Relaxed);
            register_link(self.freq_id(), dim_key(world), self.position, &this, owner);
        }
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_uuid("Freq", self.freq_id());
        nbt.put_int("Power", self.redstone_power.load(Ordering::Relaxed));
        nbt.put_bool("Added", self.added_globally.load(Ordering::Relaxed));
        if let Some(owner) = *self
            .placed_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            nbt.put_uuid("PlacedBy", owner);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        PACKAGER_LINK_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `destroy` (`linkRemoved`).
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        remove_link(self.freq_id(), world.dimension.minecraft_name, *position);
        if let Some(packager) = self.packager(world) {
            packager.recheck_if_links_present(world);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `SmartBlockEntity.lazyTickRate`: ticks between a stock link's `keepAlive`s.
const KEEP_ALIVE_TICKS: i32 = 10;

/// The stock link block entity at `position`.
#[must_use]
pub fn link_at(world: &World, position: &BlockPos) -> Option<Arc<PackagerLinkBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `FaceAttachedHorizontalDirectionalBlock.getStateForPlacement` with the
/// stock link's ceiling turn, and the power it already has. `clicked_face` is
/// the face the stock link is placed against and `look` the placer's.
fn placement_state(
    world: &World,
    block: &Block,
    pos: &BlockPos,
    clicked_face: BlockDirection,
    look: BlockDirection,
    waterlogged: bool,
) -> BlockStateId {
    // `getHorizontalDirection()` is the direction the player looks; on a
    // ceiling `PackagerLinkBlock` turns it the other way.
    let (face, facing) = match clicked_face {
        BlockDirection::Up => ("floor", look),
        BlockDirection::Down => ("ceiling", look.opposite()),
        wall => ("wall", wall),
    };
    let placed = set_props(
        block,
        block.default_state.id,
        &[
            ("face", face),
            ("facing", direction_name(facing)),
            ("waterlogged", bool_str(waterlogged)),
            ("powered", "false"),
        ],
    );
    let powered = stock_link_power(world, pos, placed) > 0;
    set_props(block, placed, &[("powered", bool_str(powered))])
}

/// Create's `PackagerLinkBlock` (`create:stock_link`).
pub struct PackagerLinkBlock;

impl BlockMetadata for PackagerLinkBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STOCK_LINK])
    }
}

impl BlockBehaviour for PackagerLinkBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        placement_state(
            args.world,
            args.block,
            args.position,
            args.direction.opposite(),
            args.player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction(),
            args.replacing.water_source(),
        )
    }

    /// A stock link placed by this server has its frequency set where it is
    /// placed (`LogisticallyLinkedItem.useOn`).
    fn placed(&self, args: PlacedArgs<'_>) {
        if let Some(link) = link_at(args.world, args.position) {
            let power = i32::from(stock_link_power(args.world, args.position, args.state_id));
            link.power_changed(args.world, power);
            link.sync(args.world);
        }
    }

    /// `neighborChanged`: `POWERED` follows the signal, and so does the
    /// stock link's standing in its network.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let power = stock_link_power(args.world, args.position, state);
        let powered = power > 0;
        let previously_powered = mods::state_prop(state, "powered") == Some("true");
        if previously_powered != powered {
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("powered", bool_str(powered))]),
                BlockFlags::NOTIFY_LISTENERS,
            );
        }
        if let Some(link) = link_at(args.world, args.position)
            && link.redstone_power.load(Ordering::Relaxed) != i32::from(power)
        {
            link.power_changed(args.world, i32::from(power));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        // A stock link or stock ticker in hand is tuned here by its item.
        BlockActionResult::Pass
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// `LogisticallyLinkedBlockItem`: the stock link's and the stock ticker's.
// ---------------------------------------------------------------------------

/// The two blocks that share a stock network's frequency: `create:stock_link`
/// and `create:stock_ticker`.
#[must_use]
pub fn is_logistically_linked_item(stack: &ItemStack) -> bool {
    is_item(stack, STOCK_LINK) || is_item(stack, stock_ticker::STOCK_TICKER)
}

/// `isTuned` (`networkFromStack`): the network the item was tuned to.
#[must_use]
pub fn network_from_stack(stack: &ItemStack) -> Option<Uuid> {
    stack
        .get_data_component::<BlockEntityDataImpl>()
        .and_then(|data| data.nbt.get_uuid("Freq"))
}

/// `assignFrequency`.
fn assign_frequency(stack: &mut ItemStack, freq: Uuid, block_entity: &'static str) {
    let mut nbt = stack
        .get_data_component::<BlockEntityDataImpl>()
        .map_or_else(NbtCompound::new, |data| data.nbt.clone());
    nbt.put_uuid("Freq", freq);
    nbt.put_string("id", block_entity.to_owned());
    stack.set_data_component(BlockEntityDataImpl { nbt });
}

/// Reads a tuned network UUID from an item stack's `BlockEntityData` `Freq` tag.
#[must_use]
pub(super) fn read_tuned_freq(stack: &ItemStack) -> Option<Uuid> {
    network_from_stack(stack)
}

/// Create's `LogisticallyLinkedBlockItem`: a stock link, ticker, redstone
/// requester or factory gauge in hand takes a network from the one it is used
/// on, and starts one otherwise.
pub struct LogisticallyLinkedItem;

impl ItemMetadata for LogisticallyLinkedItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items(
            "create",
            &[
                STOCK_LINK,
                stock_ticker::STOCK_TICKER,
                super::redstone_requester::REDSTONE_REQUESTER,
                super::factory_panel::FACTORY_GAUGE,
            ],
        )
    }
}

impl ItemBehaviour for LogisticallyLinkedItem {
    /// `use`: a tuned item forgets its network.
    fn normal_use(&self, _item: &pumpkin_data::item::Item, player: &Player) {
        let inventory = player.inventory();
        let (hand, slot_index, mut held) = {
            let main = inventory.held_item();
            if network_from_stack(&main).is_some() {
                (Hand::Right, inventory.get_selected_slot() as usize, main)
            } else {
                let off = inventory.off_hand_item();
                if network_from_stack(&off).is_some() {
                    (
                        Hand::Left,
                        pumpkin_inventory::player::player_inventory::PlayerInventory::OFF_HAND_SLOT,
                        off,
                    )
                } else {
                    return;
                }
            }
        };
        held.remove_data_component(DataComponent::BlockEntityData);
        held.patch
            .retain(|(id, _)| *id != DataComponent::BlockEntityData);
        player.sync_hand_slot(slot_index, held.clone());
        inventory.set_stack_in_hand(hand, held);
        player.send_system_message_raw(
            &TextComponent::translate("create.logistically_linked.cleared", []),
            true,
        );
        player.world().play_sound_fine(
            Sound::EntityItemFrameRemoveItem,
            SoundCategory::Blocks,
            &player.get_entity().pos.load(),
            0.75,
            1.0,
        );
    }

    /// `useOn`: used on a stock link or ticker, the item takes its network;
    /// placed otherwise, with the network it carries or a new one.
    #[expect(clippy::too_many_lines)]
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _clicked_block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() {
            return BlockActionResult::Fail;
        }
        let world = player.world();
        let sneaking = player.get_entity().is_sneaking();
        let Some(block) = Block::from_item_id(item.item.id) else {
            return BlockActionResult::Pass;
        };
        let is_ticker = block.name == stock_ticker::STOCK_TICKER;
        let block_entity = if is_ticker {
            stock_ticker::STOCK_TICKER
        } else {
            PACKAGER_LINK_BE
        };
        let tuned = network_from_stack(item);

        if !sneaking {
            let existing = link_at(&world, &location).map_or_else(
                || stock_ticker::ticker_at(&world, &location).map(|ticker| ticker.freq_id()),
                |link| Some(link.freq_id()),
            );
            if let Some(existing) = existing {
                if !may_interact(existing, player) {
                    player.send_system_message_raw(
                        &TextComponent::translate("create.logistically_linked.protected", []),
                        true,
                    );
                    return BlockActionResult::Success;
                }
                assign_frequency(item, existing, block_entity);
                player.send_system_message_raw(
                    &TextComponent::translate("create.logistically_linked.tuned", []),
                    true,
                );
                return BlockActionResult::Success;
            }
        }

        let target_pos = if is_replaceable(&world, &location) {
            location
        } else {
            location.offset(face.to_offset())
        };
        if !world.is_in_build_limit(target_pos)
            || world.is_in_spawn_protection(player, &target_pos)
            || !is_replaceable(&world, &target_pos)
        {
            return BlockActionResult::Fail;
        }
        let look = player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let state_id = if is_ticker {
            let facing = if sneaking { look } else { look.opposite() };
            set_props(
                block,
                block.default_state.id,
                &[("facing", direction_name(facing))],
            )
        } else {
            placement_state(
                &world,
                block,
                &target_pos,
                face,
                look,
                world.get_block_state_id(&target_pos) == Block::WATER.default_state.id,
            )
        };
        for shape in BlockState::from_id(state_id).get_block_collision_shapes_at(&target_pos) {
            if !world
                .get_entities_at_box(&shape.at_pos(target_pos))
                .is_empty()
            {
                return BlockActionResult::Fail;
            }
        }
        if !is_ticker
            && let Some(connected) = connected_direction(state_id)
            && packager::packager_at(&world, &target_pos.offset(connected.opposite().to_offset()))
                .is_some_and(|packager| packager.link_pos(&world).is_some())
        {
            // One stock link per packager.
            return BlockActionResult::Fail;
        }

        // A placed item keeps its network for the next one it places.
        let freq = tuned.unwrap_or_else(Uuid::new_v4);
        world.set_block_state(&target_pos, state_id, BlockFlags::NOTIFY_ALL);
        player.try_send_client_packet(&CBlockUpdate::new(
            target_pos,
            VarInt(i32::from(state_id.as_u16())),
        ));
        if is_ticker {
            if let Some(ticker) = stock_ticker::ticker_at(&world, &target_pos) {
                ticker.set_freq(freq);
                let _ = ticker.recent_summary(&world);
                ticker.sync(&world);
            }
        } else if let Some(link) = link_at(&world, &target_pos) {
            link.set_freq_and_owner(freq, Some(player.gameprofile.id));
            link.power_changed(
                &world,
                i32::from(stock_link_power(&world, &target_pos, state_id)),
            );
            link.sync(&world);
            if let Some(packager) = link.packager(&world) {
                packager.recheck_if_links_present(&world);
            }
        }

        let sound = if is_ticker {
            Sound::BlockGlassPlace
        } else {
            Sound::BlockNetheriteBlockPlace
        };
        world.play_sound_fine(
            sound,
            SoundCategory::Blocks,
            &target_pos.to_centered_f64(),
            1.0,
            0.8,
        );
        if player.gamemode.load() != GameMode::Creative {
            item.decrement(1);
        }
        let message = if tuned.is_some() {
            "create.logistically_linked.connected"
        } else {
            "create.logistically_linked.new_network_started"
        };
        player.send_system_message_raw(&TextComponent::translate(message, []), true);
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logistics_network_saved_data_matches_java_create_nbt_schema() {
        let net_id = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
        let owner = Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111);
        let mut total_links = HashSet::new();
        total_links.insert((
            Dimension::OVERWORLD.minecraft_name.to_owned(),
            BlockPos::new(10, 64, -5),
        ));
        total_links.insert((
            Dimension::THE_NETHER.minecraft_name.to_owned(),
            BlockPos::new(2, 32, 8),
        ));
        let mut map = HashMap::new();
        map.insert(
            net_id,
            Network {
                owner: Some(owner),
                locked: true,
                total_links,
                promises: None,
                links: HashMap::new(),
            },
        );

        let nbt = write_networks_nbt(&map);
        let list = nbt.get_list("LogisticsNetworks").unwrap();
        assert_eq!(list.len(), 1);
        let entry = list[0].extract_compound().unwrap();
        assert_eq!(entry.get_uuid("Id"), Some(net_id));
        assert_eq!(entry.get_uuid("Owner"), Some(owner));
        assert_eq!(entry.get_bool("Locked"), Some(true));
        let links = entry.get_list("Links").unwrap();
        assert_eq!(links.len(), 2);
        assert!(links.iter().any(|tag| {
            let c = tag.extract_compound().unwrap();
            c.get_int_array("Pos") == Some(&[10, 64, -5][..]) && c.get_string("Dim").is_none()
        }));
        assert!(links.iter().any(|tag| {
            let c = tag.extract_compound().unwrap();
            c.get_int_array("Pos") == Some(&[2, 32, 8][..])
                && c.get_string("Dim") == Some("minecraft:the_nether")
        }));

        let mut loaded = HashMap::new();
        read_networks_nbt(&nbt, &mut loaded);
        let restored = loaded.get(&net_id).unwrap();
        assert_eq!(restored.owner, Some(owner));
        assert!(restored.locked);
        assert_eq!(restored.total_links.len(), 2);
        assert!(restored.total_links.contains(&(
            Dimension::OVERWORLD.minecraft_name.to_owned(),
            BlockPos::new(10, 64, -5)
        )));
        assert!(restored.total_links.contains(&(
            Dimension::THE_NETHER.minecraft_name.to_owned(),
            BlockPos::new(2, 32, 8)
        )));
    }
}
