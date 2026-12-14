//! Create's trains, carriages, travelling points, `CarriageContraptionEntity`,
//! manual driving (`ControlsInputPacket`), HUD, honk, relocation, schedules,
//! and train persistence.
//!
//! Ported from `com.simibubi.create.content.trains.entity` and `schedule`
//! (`Train`, `Carriage`, `CarriageBogey`, `TravellingPoint`,
//! `CarriageContraptionEntity`, `CarriageSyncData`, `AddTrainPacket`,
//! `RemoveTrainPacket`, `ControlsInputPacket`, `TrainHUDUpdatePacket`,
//! `HonkPacket`, `TrainCollisionPacket`, `TrainRelocationPacket`,
//! `ScheduleEditPacket`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::{Block, BlockDirection, BlockStateId, mods};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CSetEntityMetadata;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::graph::{
    self, DimensionPalette, broadcast_custom, read_uuid_wire, send_custom_to_player,
    write_uuid_wire, write_vec3_wire,
};
use super::station::{self, StationBlockEntity};
use super::track;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::mods::create::contraption::entity::{
    block_state_to_nbt, default_actor_nbt, has_client_interaction_behaviour,
    has_client_movement_behaviour, nbt_to_block_state,
};
use crate::mods::create::contraption::gather;
use crate::mods::create::logistics::inventory;
use crate::net::ClientPlatform;
use crate::net::bedrock::BedrockClient;
use crate::server::Server;
use crate::world::World;

/// Entity type & serializer IDs.
pub const CARRIAGE_CONTRAPTION_ENTITY: &str = "create:carriage_contraption";
pub const CARRIAGE_DATA_SERIALIZER: &str = "create:carriage_data";

/// S2C & C2S train packet channels (`AllPackets`).
pub const ADD_TRAIN: &str = "create:add_train";
pub const REMOVE_TRAIN: &str = "create:remove_train";
pub const CONTROLS_INPUT: &str = "create:controls_input";
pub const CONTROLS_ABORT: &str = "create:controls_abort";
pub const C_TRAIN_HUD: &str = "create:c_train_hud";
pub const S_TRAIN_HUD: &str = "create:s_train_hud";
pub const C_TRAIN_HONK: &str = "create:c_train_honk";
pub const S_TRAIN_HONK: &str = "create:s_train_honk";
pub const S_TRAIN_PROMPT: &str = "create:s_train_prompt";
pub const TRAIN_COLLISION: &str = "create:train_collision";
pub const RELOCATE_TRAIN: &str = "create:relocate_train";
pub const CONFIGURE_SCHEDULE: &str = "create:configure_schedule";
pub const TRAIN_MAP_REQUEST: &str = "create:train_map_request";

/// `CTrains` default top speed (blocks/tick) and acceleration.
const MAX_TRAIN_SPEED: f64 = 1.4;
const TRAIN_ACCEL: f64 = 0.05;
const CONTROLS_TIMEOUT: i32 = 30;

/// One wheel axle point moving along a `TrackGraph` edge.
#[derive(Debug, Clone)]
pub struct TravellingPoint {
    pub node1: i32,
    pub node2: i32,
    pub position: f64,
    pub world_pos: Vector3<f64>,
}

impl TravellingPoint {
    #[must_use]
    pub const fn new(node1: i32, node2: i32, position: f64, world_pos: Vector3<f64>) -> Self {
        Self {
            node1,
            node2,
            position,
            world_pos,
        }
    }

    /// Advances this point by `distance` along `graph` edges and updates `world_pos`.
    pub fn travel(&mut self, graph: &graph::TrackGraph, distance: f64) -> f64 {
        let mut remaining = distance;
        for _ in 0..8 {
            if remaining.abs() < 1e-6 {
                break;
            }
            let (Some(n1), Some(n2), Some(edge)) = (
                graph.nodes.get(&self.node1),
                graph.nodes.get(&self.node2),
                graph.edges.get(&(self.node1, self.node2)),
            ) else {
                break;
            };
            let len = edge.length(n1, n2);
            let next_pos = self.position + remaining;
            if next_pos >= 0.0 && next_pos <= len {
                self.position = next_pos;
                self.world_pos = edge.position_at(n1, n2, self.position / len);
                return distance;
            }
            if next_pos > len {
                remaining = next_pos - len;
                // Advance past node2 onto an outgoing edge other than back to node1.
                let next_node = graph
                    .neighbors_of(self.node2)
                    .into_iter()
                    .find(|&n| n != self.node1);
                if let Some(n3) = next_node {
                    self.node1 = self.node2;
                    self.node2 = n3;
                    self.position = 0.0;
                } else {
                    self.position = len;
                    self.world_pos = edge.position_at(n1, n2, 1.0);
                    return distance - remaining;
                }
            } else {
                // Moving backwards past node1.
                remaining = next_pos;
                let prev_node = graph
                    .neighbors_of(self.node1)
                    .into_iter()
                    .find(|&n| n != self.node2);
                if let Some(n0) = prev_node {
                    let prev_len = graph
                        .edges
                        .get(&(n0, self.node1))
                        .and_then(|e| {
                            Some(e.length(graph.nodes.get(&n0)?, graph.nodes.get(&self.node1)?))
                        })
                        .unwrap_or(1.0);
                    self.node2 = self.node1;
                    self.node1 = n0;
                    self.position = prev_len;
                } else {
                    self.position = 0.0;
                    self.world_pos = edge.position_at(n1, n2, 0.0);
                    return distance - remaining;
                }
            }
        }
        distance
    }
}

#[derive(Debug, Clone)]
pub struct CarriageBogey {
    pub block_id: u16,
    pub upside_down: bool,
    pub bogey_data: NbtCompound,
    pub leading: TravellingPoint,
    pub trailing: TravellingPoint,
}

#[derive(Debug, Clone)]
pub struct Carriage {
    pub bogeys: [Option<CarriageBogey>; 2],
    pub bogey_spacing: i32,
    pub blocks: Vec<(BlockPos, BlockStateId, Option<NbtCompound>)>,
    pub controls_locals: Vec<BlockPos>,
    pub seats: Vec<BlockPos>,
    pub orientation: BlockDirection,
    pub anchor: BlockPos,
    pub entity_id: Option<i32>,
}

impl Carriage {
    #[must_use]
    pub fn world_pos(&self) -> Vector3<f64> {
        if let Some(ref b1) = self.bogeys[0] {
            let p1 = (b1.leading.world_pos + b1.trailing.world_pos) * 0.5;
            if let Some(ref b2) = self.bogeys[1] {
                let p2 = (b2.leading.world_pos + b2.trailing.world_pos) * 0.5;
                return (p1 + p2) * 0.5;
            }
            return p1;
        }
        self.anchor.to_centered_f64()
    }

    /// Encodes `CarriageSyncData` for synched entity data slot 12 (`create:carriage_data`).
    #[must_use]
    pub fn encode_sync_data(&self, leading_carriage: bool) -> Vec<u8> {
        let mut buf = Vec::with_capacity(64);
        let _ = buf.write_bool(leading_carriage);
        let Some(ref b1) = self.bogeys[0] else {
            // Fallback anchors.
            let _ = buf.write_bool(true);
            let p = self.world_pos();
            write_vec3_wire(&mut buf, p);
            write_vec3_wire(&mut buf, p);
            write_vec3_wire(&mut buf, p);
            return buf;
        };
        let _ = buf.write_bool(false); // isFallback = false
        let points: [Option<&TravellingPoint>; 4] = [
            Some(&b1.leading),
            Some(&b1.trailing),
            self.bogeys[1].as_ref().map(|b| &b.leading),
            self.bogeys[1].as_ref().map(|b| &b.trailing),
        ];
        for pt in points {
            if let Some(p) = pt {
                let _ = buf.write_bool(false); // isNull = false
                let _ = buf.write_i32_be(p.node1);
                let _ = buf.write_i32_be(p.node2);
                let _ = buf.write_f32_be(p.position as f32);
            } else {
                let _ = buf.write_bool(true); // terminator for single-bogey carriage
                break;
            }
        }
        let _ = buf.write_f32_be(0.0); // distanceToDestination
        buf
    }

    pub fn write_add_train_wire(&self, buf: &mut Vec<u8>) {
        if let Some(ref b1) = self.bogeys[0] {
            write_bogey_wire(buf, b1);
        }
        if let Some(ref b2) = self.bogeys[1] {
            let _ = buf.write_bool(true);
            write_bogey_wire(buf, b2);
        } else {
            let _ = buf.write_bool(false);
        }
        let _ = buf.write_var_int(&VarInt(self.bogey_spacing));
    }
}

fn write_bogey_wire(buf: &mut Vec<u8>, b: &CarriageBogey) {
    let _ = buf.write_var_int(&VarInt(i32::from(b.block_id)));
    let _ = buf.write_bool(b.upside_down);
    let _ = buf.write_nbt(NbtTag::Compound(b.bogey_data.clone()));
}

#[derive(Debug, Clone)]
pub struct Train {
    pub id: Uuid,
    pub owner: Option<Uuid>,
    pub graph_id: Uuid,
    pub carriages: Vec<Carriage>,
    pub carriage_spacing: Vec<i32>,
    pub double_ended: bool,
    pub speed: f64,
    pub target_speed: f64,
    pub throttle: f64,
    pub fuel: i32,
    pub name: String,
    pub icon: String,
    pub map_color: i32,
    pub station_id: Option<Uuid>,
    pub backwards: bool,
    pub derailed: bool,
    pub schedule: Option<NbtCompound>,
    pub sync_ticks: i32,
}

impl Train {
    /// Encodes `AddTrainPacket` (`create:add_train`) matching Create 6.0.10 wire layout.
    #[must_use]
    pub fn encode_add_packet(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(128);
        write_uuid_wire(&mut buf, self.id);
        if let Some(owner) = self.owner {
            let _ = buf.write_bool(true);
            write_uuid_wire(&mut buf, owner);
        } else {
            let _ = buf.write_bool(false);
        }
        let _ = buf.write_var_int(&VarInt(self.carriages.len() as i32));
        for c in &self.carriages {
            c.write_add_train_wire(&mut buf);
        }
        let _ = buf.write_var_int(&VarInt(self.carriage_spacing.len() as i32));
        for &sp in &self.carriage_spacing {
            let _ = buf.write_var_int(&VarInt(sp));
        }
        let _ = buf.write_bool(self.double_ended);
        let _ = buf.write_nbt(NbtTag::String(self.name.as_str().into()));
        let _ = buf.write_string(&self.icon);
        let _ = buf.write_i32_be(self.map_color);
        buf
    }

    #[must_use]
    pub fn encode_remove_packet(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(16);
        write_uuid_wire(&mut buf, self.id);
        buf
    }
}

struct ActiveControl {
    player_id: Uuid,
    keys: HashSet<i32>,
    timeout: i32,
}

#[derive(Default)]
struct TrainStore {
    trains: HashMap<Uuid, Train>,
    entities: HashMap<i32, Weak<CarriageContraptionEntity>>,
    controls: HashMap<i32, ActiveControl>,
}

static TRAINS: OnceLock<Mutex<TrainStore>> = OnceLock::new();

fn store() -> &'static Mutex<TrainStore> {
    TRAINS.get_or_init(|| Mutex::new(TrainStore::default()))
}

// ---------------------------------------------------------------------------
// `CarriageContraptionEntity` (`create:carriage_contraption`)
// ---------------------------------------------------------------------------

/// Create's `CarriageContraptionEntity` (`create:carriage_contraption`).
pub struct CarriageContraptionEntity {
    pub entity: Entity,
    pub train_id: Uuid,
    pub carriage_index: i32,
    pub graph_id: Uuid,
    pub orientation: BlockDirection,
    pub controls_locals: Vec<BlockPos>,
    pub spawn_nbt: NbtCompound,
    controlled_by: Mutex<Option<Uuid>>,
    stalled: AtomicBool,
    sync_data: Mutex<Vec<u8>>,
}

impl CarriageContraptionEntity {
    #[must_use]
    pub fn from_entity(entity: Entity) -> Arc<Self> {
        Arc::new(Self {
            entity,
            train_id: Uuid::nil(),
            carriage_index: 0,
            graph_id: Uuid::nil(),
            orientation: BlockDirection::North,
            controls_locals: Vec::new(),
            spawn_nbt: NbtCompound::new(),
            controlled_by: Mutex::new(None),
            stalled: AtomicBool::new(false),
            sync_data: Mutex::new(Vec::new()),
        })
    }

    /// Builds metadata packet covering slots 8..14, including `NeoForge` modded slot 12.
    #[must_use]
    pub fn build_metadata_packet(&self) -> CSetEntityMetadata {
        let mut buf = Vec::with_capacity(96);
        // Slot 8: STALLED (BOOLEAN = 8)
        let _ = buf.write_u8(8);
        let _ = buf.write_var_int(&VarInt(8));
        let _ = buf.write_bool(self.stalled.load(Ordering::Relaxed));

        // Slot 9: CONTROLLED_BY (OPTIONAL_UUID = 13)
        let ctrl = *self
            .controlled_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = buf.write_u8(9);
        let _ = buf.write_var_int(&VarInt(13));
        if let Some(uid) = ctrl {
            let _ = buf.write_bool(true);
            write_uuid_wire(&mut buf, uid);
        } else {
            let _ = buf.write_bool(false);
        }

        // Slot 11: INITIAL_ORIENTATION (DIRECTION = 12)
        let _ = buf.write_u8(11);
        let _ = buf.write_var_int(&VarInt(12));
        let _ = buf.write_var_int(&VarInt(crate::mods::create::contraption::direction_3d(
            self.orientation,
        )));

        // Slot 12: CARRIAGE_DATA (NeoForge modded serializer 256 + id("create:carriage_data"))
        if let Some(ser_id) = mods::entity_data_serializer_wire_id(CARRIAGE_DATA_SERIALIZER) {
            let sync = self
                .sync_data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if !sync.is_empty() {
                let _ = buf.write_u8(12);
                let _ = buf.write_var_int(&VarInt(ser_id));
                buf.extend_from_slice(&sync);
            }
        }

        // Slot 13: TRACK_GRAPH (OPTIONAL_UUID = 13)
        let _ = buf.write_u8(13);
        let _ = buf.write_var_int(&VarInt(13));
        if self.graph_id.is_nil() {
            let _ = buf.write_bool(false);
        } else {
            let _ = buf.write_bool(true);
            write_uuid_wire(&mut buf, self.graph_id);
        }

        // Slot 14: SCHEDULED (BOOLEAN = 8)
        let _ = buf.write_u8(14);
        let _ = buf.write_var_int(&VarInt(8));
        let _ = buf.write_bool(false);

        let _ = buf.write_u8(0xFF);
        CSetEntityMetadata::new(VarInt(self.entity.entity_id), buf.into_boxed_slice())
    }

    pub fn broadcast_metadata(&self, world: &World) {
        let pkt = self.build_metadata_packet();
        for player in world.players.load().iter() {
            if let ClientPlatform::Java(client) = &*player.client
                && let Ok(bytes) = client.serialize_packet(&pkt)
            {
                client.try_enqueue_packet(bytes);
            }
        }
    }

    pub fn update_sync_data(&self, bytes: Vec<u8>) {
        *self
            .sync_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = bytes;
    }

    pub fn set_controlled_by(&self, world: &World, uid: Option<Uuid>) {
        *self
            .controlled_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = uid;
        self.broadcast_metadata(world);
    }
}

impl EntityBase for CarriageContraptionEntity {
    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&crate::entity::living::LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn Any {
        self
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_uuid("TrainId", self.train_id);
        nbt.put_int("CarriageIndex", self.carriage_index);
    }

    fn read_custom_nbt(&self, _nbt: &NbtCompound) {}

    fn is_pushable(&self) -> bool {
        false
    }

    fn is_pushed_by_fluids(&self) -> bool {
        false
    }

    fn is_immune_to_explosion(&self) -> bool {
        true
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        _amount: f32,
        _damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        _source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        false
    }

    fn interact(
        &self,
        _player: &Arc<Player>,
        _item_stack: &mut pumpkin_data::item_stack::ItemStack,
    ) -> bool {
        false
    }

    fn neoforge_spawn_data(&self) -> Option<Vec<u8>> {
        let mut payload = Vec::new();
        payload
            .write_compound_nbt_with_version(
                Some(&self.spawn_nbt),
                &pumpkin_util::version::JavaMinecraftVersion::V_1_21,
            )
            .ok()?;
        let mut out = Vec::with_capacity(payload.len() + 10);
        out.write_var_int(&VarInt(self.entity.entity_id)).ok()?;
        out.write_var_int(&VarInt(i32::try_from(payload.len()).ok()?))
            .ok()?;
        out.extend_from_slice(&payload);
        Some(out)
    }

    fn send_bedrock_spawn_packet(&self, _client: &BedrockClient) {}
}

#[expect(clippy::too_many_lines)]
fn build_carriage_spawn_nbt(
    train_id: Uuid,
    carriage_index: i32,
    carriage: &Carriage,
) -> NbtCompound {
    let mut palette_map: HashMap<BlockStateId, i32> = HashMap::new();
    let mut palette: Vec<NbtTag> = Vec::new();
    let mut block_list: Vec<NbtTag> = Vec::new();
    let mut min = [0i32; 3];
    let mut max = [1i32; 3];

    for (local, state, be_nbt) in &carriage.blocks {
        min[0] = min[0].min(local.0.x);
        min[1] = min[1].min(local.0.y);
        min[2] = min[2].min(local.0.z);
        max[0] = max[0].max(local.0.x + 1);
        max[1] = max[1].max(local.0.y + 1);
        max[2] = max[2].max(local.0.z + 1);

        let idx = *palette_map.entry(*state).or_insert_with(|| {
            let i = palette.len() as i32;
            palette.push(block_state_to_nbt(*state));
            i
        });
        let mut entry = NbtCompound::new();
        entry.put_long("Pos", local.as_long());
        entry.put_int("State", idx);
        if let Some(data) = be_nbt {
            entry.put_compound("Data", data.clone());
        }
        block_list.push(NbtTag::Compound(entry));
    }

    let mut blocks_comp = NbtCompound::new();
    blocks_comp.put("Palette", NbtTag::List(palette));
    blocks_comp.put("BlockList", NbtTag::List(block_list));

    let mut actors: Vec<NbtTag> = Vec::new();
    let mut interactors: Vec<NbtTag> = Vec::new();
    for (local, state, _) in &carriage.blocks {
        let block = Block::from_state_id(*state);
        if has_client_movement_behaviour(block) {
            actors.push(default_actor_nbt(*local));
        }
        if has_client_interaction_behaviour(block) {
            let mut c = NbtCompound::new();
            inventory::write_block_pos(&mut c, "Pos", *local);
            interactors.push(NbtTag::Compound(c));
        }
    }
    let seats: Vec<NbtTag> = carriage
        .seats
        .iter()
        .map(|&p| {
            let mut c = NbtCompound::new();
            inventory::write_block_pos(&mut c, "Pos", p);
            NbtTag::Compound(c)
        })
        .collect();

    let mut contraption = NbtCompound::new();
    contraption.put_string("Type", "create:carriage".to_owned());
    contraption.put_string(
        "AssemblyDirection",
        crate::mods::create::contraption::elevator::enum_name(carriage.orientation).to_owned(),
    );
    contraption.put_bool("FrontControls", !carriage.controls_locals.is_empty());
    contraption.put_bool("BackControls", false);
    contraption.put_bool("FrontBlazeConductor", false);
    contraption.put_bool("BackBlazeConductor", false);
    contraption.put("ConductorSeats", NbtTag::List(Vec::new()));
    let mut sq = NbtCompound::new();
    sq.put_int("Offset", 0);
    sq.put("Sources", NbtTag::List(Vec::new()));
    contraption.put_compound("SoundQueue", sq);
    contraption.put_compound("Blocks", blocks_comp);
    contraption.put("Actors", NbtTag::List(actors));
    contraption.put("CapturedMultiblocks", NbtTag::List(Vec::new()));
    contraption.put("DisabledActors", NbtTag::List(Vec::new()));
    contraption.put("Interactors", NbtTag::List(interactors));
    contraption.put("Superglue", NbtTag::List(Vec::new()));
    contraption.put("Seats", NbtTag::List(seats));
    contraption.put("Passengers", NbtTag::List(Vec::new()));
    contraption.put("SubContraptions", NbtTag::List(Vec::new()));
    inventory::write_block_pos(&mut contraption, "Anchor", carriage.anchor);
    contraption.put_bool("Stalled", false);
    contraption.put_bool("BottomlessSupply", false);
    contraption.put(
        "BoundsFront",
        NbtTag::List(vec![
            NbtTag::Float(min[0] as f32),
            NbtTag::Float(min[1] as f32),
            NbtTag::Float(min[2] as f32),
            NbtTag::Float(max[0] as f32),
            NbtTag::Float(max[1] as f32),
            NbtTag::Float(max[2] as f32),
        ]),
    );

    let mut root = NbtCompound::new();
    root.put_compound("Contraption", contraption);
    root.put_bool("Stalled", false);
    root.put_bool("Initialized", true);
    root.put(
        "CachedMotion",
        NbtTag::List(vec![
            NbtTag::Double(0.0),
            NbtTag::Double(0.0),
            NbtTag::Double(0.0),
        ]),
    );
    root.put_string(
        "InitialOrientation",
        crate::mods::create::contraption::elevator::enum_name(carriage.orientation).to_owned(),
    );
    root.put_bool("Placed", false);
    root.put_float("Yaw", 0.0);
    root.put_float("Pitch", 0.0);
    root.put_uuid("TrainId", train_id);
    root.put_int("CarriageIndex", carriage_index);
    root
}

// ---------------------------------------------------------------------------
// Train Assembly, Disassembly, Queries & Ticking
// ---------------------------------------------------------------------------

/// Assembles a train from the bogeys standing on the track line ahead of `station`.
#[expect(clippy::too_many_lines)]
pub fn assemble_from_station(
    world: &Arc<World>,
    station: &StationBlockEntity,
    owner: Uuid,
) -> Result<Uuid, String> {
    let track_pos = station.target_track_pos();
    let track_state = world.get_block_state_id(&track_pos);
    if !track::is_orthogonal_shape(track_state) {
        return Err("Station track must be straight".to_owned());
    }
    let dir = match mods::state_prop(track_state, "shape") {
        Some("xo") => BlockDirection::East,
        _ => BlockDirection::South,
    };

    // Scan up to 128 blocks ahead along the track for bogeys standing 1 block above the rails.
    let mut bogey_positions: Vec<BlockPos> = Vec::new();
    for step in 0..128 {
        let p = BlockPos::new(
            track_pos.0.x + dir.to_offset().x * step,
            track_pos.0.y,
            track_pos.0.z + dir.to_offset().z * step,
        );
        if world.get_block(&p).name != track::TRACK {
            break;
        }
        let above = p.up();
        let b = world.get_block(&above);
        if matches!(b.name, station::SMALL_BOGEY | station::LARGE_BOGEY) {
            bogey_positions.push(above);
        }
    }
    if bogey_positions.is_empty() {
        return Err("No bogeys found on station track".to_owned());
    }

    graph::propagate_rail_added(world, track_pos);
    let (graph_id, node1, node2) = {
        let mgr = graph::railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((gid, e0, e1)) = mgr.find_edge_at(world, track_pos) else {
            return Err("Station track is not connected to a track graph".to_owned());
        };
        let g = mgr.graphs.get(&gid).ok_or("Missing track graph")?;
        let n1 = *g.nodes_by_loc.get(&e0).ok_or("Missing start node")?;
        let n2 = *g.nodes_by_loc.get(&e1).ok_or("Missing end node")?;
        (gid, n1, n2)
    };

    let anchor = bogey_positions[0];
    let gathered = gather::search(world, anchor.0, track_pos.0)
        .map_err(|e| format!("Could not gather train blocks: {e}"))?
        .ok_or_else(|| "No train blocks found on bogey".to_owned())?;

    let mut blocks = Vec::new();
    let mut controls_locals = Vec::new();
    let mut seats = Vec::new();
    let mut to_clear = Vec::new();
    for &world_vec in &gathered.blocks {
        let world_pos = BlockPos(world_vec);
        let state = world.get_block_state_id(&world_pos);
        let block = Block::from_state_id(state);
        if block.name == track::TRACK {
            continue;
        }
        let local = BlockPos(world_pos.0 - anchor.0);
        if block.name == station::CONTROLS {
            controls_locals.push(local);
        } else if block.name.ends_with("_seat") {
            seats.push(local);
        }
        let be_nbt = world.get_block_entity(&world_pos).map(|be| {
            let mut n = NbtCompound::new();
            be.write_nbt(&mut n);
            n
        });
        blocks.push((local, state, be_nbt));
        to_clear.push(world_pos);
    }

    if controls_locals.is_empty() {
        return Err("Train needs at least one Train Controls block".to_owned());
    }

    let first_block = world.get_block(&anchor);
    let bogey_data = world
        .get_block_entity(&anchor)
        .and_then(|be| {
            be.as_any()
                .downcast_ref::<station::StandardBogeyBlockEntity>()
                .map(station::StandardBogeyBlockEntity::bogey_data)
        })
        .unwrap_or_default();

    let world_anchor = anchor.to_centered_f64();
    let bogey = CarriageBogey {
        block_id: first_block.id.as_u16(),
        upside_down: false,
        bogey_data,
        leading: TravellingPoint::new(node1, node2, 0.5, world_anchor),
        trailing: TravellingPoint::new(node1, node2, 0.5, world_anchor),
    };

    // Clear gathered blocks from the world (leaves tracks intact).
    for p in &to_clear {
        world.remove_block_entity(p);
        world.set_block_state(p, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
    }

    let train_id = Uuid::new_v4();
    let orientation = dir.rotate_clockwise();
    let mut carriage = Carriage {
        bogeys: [Some(bogey), None],
        bogey_spacing: 0,
        blocks,
        controls_locals: controls_locals.clone(),
        seats,
        orientation,
        anchor,
        entity_id: None,
    };

    let spawn_nbt = build_carriage_spawn_nbt(train_id, 0, &carriage);
    let sync_bytes = carriage.encode_sync_data(true);

    // Build & register Train, broadcast AddTrainPacket BEFORE spawning CarriageContraptionEntity!
    let mut train = Train {
        id: train_id,
        owner: Some(owner),
        graph_id,
        carriages: vec![carriage.clone()],
        carriage_spacing: Vec::new(),
        double_ended: controls_locals.len() >= 2,
        speed: 0.0,
        target_speed: 0.0,
        throttle: 1.0,
        fuel: 0,
        name: "Train".to_owned(),
        icon: "create:traditional".to_owned(),
        map_color: 0,
        station_id: Some(station.station_id()),
        backwards: false,
        derailed: false,
        schedule: None,
        sync_ticks: 0,
    };

    let add_payload = train.encode_add_packet();
    broadcast_custom(world, ADD_TRAIN, &add_payload);

    if let Some(etype) = EntityType::from_name(CARRIAGE_CONTRAPTION_ENTITY) {
        let base_entity = Entity::new(world.clone(), world_anchor, etype);
        let eid = base_entity.entity_id;
        let cce = Arc::new(CarriageContraptionEntity {
            entity: base_entity,
            train_id,
            carriage_index: 0,
            graph_id,
            orientation,
            controls_locals,
            spawn_nbt,
            controlled_by: Mutex::new(None),
            stalled: AtomicBool::new(false),
            sync_data: Mutex::new(sync_bytes),
        });
        carriage.entity_id = Some(eid);
        train.carriages[0].entity_id = Some(eid);

        world.spawn_entity(Arc::clone(&cce) as Arc<dyn EntityBase>);
        cce.broadcast_metadata(world);

        let mut st = store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.entities.insert(eid, Arc::downgrade(&cce));
        st.trains.insert(train_id, train);
    } else {
        store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .trains
            .insert(train_id, train);
    }

    graph::railways()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .dirty = true;
    Ok(train_id)
}

/// Disassembles `train_id`, placing its carriage blocks back into the world and removing the train.
pub fn disassemble_train(world: &Arc<World>, train_id: Uuid) {
    let removed = {
        let mut st = store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = st.trains.remove(&train_id);
        if let Some(ref tr) = t {
            for c in &tr.carriages {
                if let Some(eid) = c.entity_id {
                    st.controls.remove(&eid);
                    if let Some(weak) = st.entities.remove(&eid)
                        && let Some(ent) = weak.upgrade()
                    {
                        world.remove_entity(ent.as_ref());
                    }
                }
            }
        }
        t
    };
    let Some(train) = removed else {
        return;
    };
    for carriage in &train.carriages {
        let origin_f = carriage.world_pos();
        let origin = BlockPos::new(
            origin_f.x.floor() as i32,
            origin_f.y.floor() as i32,
            origin_f.z.floor() as i32,
        );
        for (local, state, _be_nbt) in &carriage.blocks {
            let target = BlockPos(origin.0 + local.0);
            if world.is_in_build_limit(target) {
                world.set_block_state(&target, *state, BlockFlags::NOTIFY_ALL);
            }
        }
    }
    let payload = train.encode_remove_packet();
    broadcast_custom(world, REMOVE_TRAIN, &payload);
    graph::railways()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .dirty = true;
}

/// Returns the train currently stopped at `station_id`, if any.
#[must_use]
pub fn train_at_station(station_id: Uuid) -> Option<Uuid> {
    let st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.trains
        .values()
        .find(|t| t.station_id == Some(station_id))
        .map(|t| t.id)
}

/// Returns whether any live train carriage is within 2 blocks of `track_pos` (for `TrackObserver`).
#[must_use]
pub fn any_train_near(_world: &World, track_pos: BlockPos) -> bool {
    let target = track_pos.to_centered_f64();
    let st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.trains.values().any(|t| {
        t.carriages
            .iter()
            .any(|c| c.world_pos().squared_distance_to_vec(&target) <= 4.0)
    })
}

/// Updates a train's name/icon/color (`TrainEditPacket`) and broadcasts `TrainEditReturnPacket`.
pub fn update_train_metadata(
    world: &World,
    train_id: Uuid,
    name: &str,
    icon: &str,
    map_color: i32,
) {
    let found = {
        let mut st = store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(t) = st.trains.get_mut(&train_id) {
            name.clone_into(&mut t.name);
            icon.clone_into(&mut t.icon);
            t.map_color = map_color;
            true
        } else {
            false
        }
    };
    if found {
        let mut buf = Vec::with_capacity(64);
        write_uuid_wire(&mut buf, train_id);
        let _ = buf.write_string(name);
        let _ = buf.write_string(icon);
        let _ = buf.write_i32_be(map_color);
        broadcast_custom(world, station::S_CONFIGURE_TRAIN, &buf);
        graph::railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dirty = true;
    }
}

/// Sends `AddTrainPacket` for every existing train to a joining player.
pub fn sync_all_trains_to_player(player: &Player) {
    let packets: Vec<Vec<u8>> = {
        let st = store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.trains.values().map(Train::encode_add_packet).collect()
    };
    for payload in packets {
        send_custom_to_player(player, ADD_TRAIN, &payload);
    }
}

/// Called from `contraption::entity::handle_interact` if `entity_id` is a `CarriageContraptionEntity`.
pub fn try_handle_carriage_interact(player: &Player, entity_id: i32, local_pos: BlockPos) -> bool {
    let entity = {
        let st = store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.entities.get(&entity_id).and_then(Weak::upgrade)
    };
    let Some(cce) = entity else {
        return false;
    };
    if !cce.controls_locals.contains(&local_pos) || player.gamemode.load() == GameMode::Spectator {
        return true;
    }
    let world = player.world();
    let mut st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = st.controls.get(&entity_id)
        && existing.player_id == player.gameprofile.id
    {
        st.controls.remove(&entity_id);
        drop(st);
        cce.set_controlled_by(&world, None);
        send_custom_to_player(player, CONTROLS_ABORT, &[]);
        return true;
    }
    st.controls.insert(
        entity_id,
        ActiveControl {
            player_id: player.gameprofile.id,
            keys: HashSet::new(),
            timeout: CONTROLS_TIMEOUT,
        },
    );
    drop(st);
    cce.set_controlled_by(&world, Some(player.gameprofile.id));
    true
}

/// Per-server-tick train movement, manual control timeout, and sync broadcast.
#[expect(clippy::too_many_lines)]
pub fn tick_all(server: &Server) {
    let worlds = server.worlds.load();
    let Some(overworld) = worlds.first() else {
        return;
    };

    let mut st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if st.trains.is_empty() && st.controls.is_empty() {
        return;
    }

    // Expire stale control sessions and collect target speeds from held keys.
    let mut expired: Vec<(i32, Uuid)> = Vec::new();
    let mut manual_accel: HashMap<Uuid, (f64, bool)> = HashMap::new();
    let entities_snapshot: HashMap<i32, Arc<CarriageContraptionEntity>> = st
        .entities
        .iter()
        .filter_map(|(&id, w)| Some((id, w.upgrade()?)))
        .collect();

    for (&eid, ctrl) in &mut st.controls {
        ctrl.timeout -= 1;
        if ctrl.timeout <= 0 {
            expired.push((eid, ctrl.player_id));
            continue;
        }
        if let Some(cce) = entities_snapshot.get(&eid) {
            let fwd = ctrl.keys.contains(&0);
            let back = ctrl.keys.contains(&1);
            let accel = if fwd && !back {
                1.0
            } else if back && !fwd {
                -0.25
            } else {
                0.0
            };
            manual_accel.insert(cce.train_id, (accel, ctrl.keys.contains(&4)));
        }
    }
    for (eid, uid) in expired {
        st.controls.remove(&eid);
        if let Some(cce) = entities_snapshot.get(&eid) {
            cce.set_controlled_by(overworld, None);
        }
        if let Some(p) = overworld.get_player_by_uuid(uid) {
            send_custom_to_player(&p, CONTROLS_ABORT, &[]);
        }
    }

    // Advance every train along its TrackGraph.
    let mgr = graph::railways()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut hud_updates: Vec<(Uuid, f64, f64, i32)> = Vec::new();
    let mut meta_updates: Vec<(Arc<CarriageContraptionEntity>, Vector3<f64>, Vec<u8>)> = Vec::new();

    for train in st.trains.values_mut() {
        if let Some(&(accel, _brake)) = manual_accel.get(&train.id) {
            let cap = MAX_TRAIN_SPEED * train.throttle.clamp(1.0 / 18.0, 1.0);
            train.target_speed = accel * cap;
            if accel.abs() > 0.0 {
                train.station_id = None;
            }
        } else {
            train.target_speed = 0.0;
        }

        // Smooth acceleration / braking.
        if (train.speed - train.target_speed).abs() <= TRAIN_ACCEL {
            train.speed = train.target_speed;
        } else if train.speed < train.target_speed {
            train.speed += TRAIN_ACCEL;
        } else {
            train.speed -= TRAIN_ACCEL;
        }

        if train.speed.abs() > 1e-5
            && let Some(g) = mgr.graphs.get(&train.graph_id)
        {
            for carriage in &mut train.carriages {
                if let Some(ref mut b1) = carriage.bogeys[0] {
                    b1.leading.travel(g, train.speed);
                    b1.trailing.travel(g, train.speed);
                }
                if let Some(ref mut b2) = carriage.bogeys[1] {
                    b2.leading.travel(g, train.speed);
                    b2.trailing.travel(g, train.speed);
                }
            }
        }

        train.sync_ticks += 1;
        if train.sync_ticks >= 3 {
            train.sync_ticks = 0;
            for (idx, carriage) in train.carriages.iter().enumerate() {
                if let Some(eid) = carriage.entity_id
                    && let Some(cce) = entities_snapshot.get(&eid)
                {
                    let leading = (train.speed >= 0.0 && idx == 0)
                        || (train.speed < 0.0 && idx + 1 == train.carriages.len());
                    meta_updates.push((
                        Arc::clone(cce),
                        carriage.world_pos(),
                        carriage.encode_sync_data(leading),
                    ));
                }
            }
            if manual_accel.contains_key(&train.id) {
                hud_updates.push((train.id, train.throttle, train.speed, train.fuel));
            }
        }
    }
    drop(mgr);
    drop(st);

    for (cce, pos, sync_bytes) in meta_updates {
        cce.entity.set_pos(pos);
        cce.update_sync_data(sync_bytes);
        cce.broadcast_metadata(overworld);
    }
    for (tid, throttle, speed, fuel) in hud_updates {
        let mut buf = Vec::with_capacity(38);
        write_uuid_wire(&mut buf, tid);
        let _ = buf.write_bool(true);
        let _ = buf.write_f64_be(throttle);
        let _ = buf.write_f64_be(speed);
        let _ = buf.write_var_int(&VarInt(fuel));
        broadcast_custom(overworld, S_TRAIN_HUD, &buf);
    }
}

// ---------------------------------------------------------------------------
// C2S Train Packet Handlers
// ---------------------------------------------------------------------------

/// C2S `create:controls_input` (`ControlsInputPacket`).
pub fn handle_controls_input(player: &Player, mut data: &[u8]) {
    let Ok(count) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(len) = usize::try_from(count) else {
        return;
    };
    if len > 16 {
        return;
    }
    let mut keys = Vec::with_capacity(len);
    for _ in 0..len {
        let Ok(k) = data.get_var_int().map(|v| v.0) else {
            return;
        };
        keys.push(k);
    }
    let Ok(press) = data.get_bool() else {
        return;
    };
    let Ok(entity_id) = data.get_i32_be() else {
        return;
    };
    let Ok(_controls_pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(stop_controlling) = data.get_bool() else {
        return;
    };

    let world = player.world();
    let mut st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if stop_controlling || (press && keys.contains(&5)) {
        st.controls.remove(&entity_id);
        let cce = st.entities.get(&entity_id).and_then(Weak::upgrade);
        drop(st);
        if let Some(cce) = cce {
            cce.set_controlled_by(&world, None);
        }
        send_custom_to_player(player, CONTROLS_ABORT, &[]);
        return;
    }
    let entry = st
        .controls
        .entry(entity_id)
        .or_insert_with(|| ActiveControl {
            player_id: player.gameprofile.id,
            keys: HashSet::new(),
            timeout: CONTROLS_TIMEOUT,
        });
    if entry.player_id != player.gameprofile.id {
        return;
    }
    entry.timeout = CONTROLS_TIMEOUT;
    for k in keys {
        if press {
            entry.keys.insert(k);
        } else {
            entry.keys.remove(&k);
        }
    }
}

/// C2S `create:c_train_hud` (`TrainHUDUpdatePacket.Serverbound`).
pub fn handle_train_hud(player: &Player, mut data: &[u8]) {
    let Some(train_id) = read_uuid_wire(&mut data) else {
        return;
    };
    let throttle = if data.get_bool().unwrap_or(false) {
        data.get_f64_be().ok()
    } else {
        None
    };
    let Some(throttle) = throttle else {
        return;
    };
    let clamped = throttle.clamp(1.0 / 18.0, 1.0);
    let _ = player;
    let mut st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(t) = st.trains.get_mut(&train_id) {
        t.throttle = clamped;
    }
}

/// C2S `create:c_train_honk` (`HonkPacket.Serverbound`) -> broadcasts `create:s_train_honk`.
pub fn handle_train_honk(player: &Player, mut data: &[u8]) {
    let Some(train_id) = read_uuid_wire(&mut data) else {
        return;
    };
    let Ok(is_honk) = data.get_bool() else {
        return;
    };
    let mut buf = Vec::with_capacity(17);
    write_uuid_wire(&mut buf, train_id);
    let _ = buf.write_bool(is_honk);
    broadcast_custom(&player.world(), S_TRAIN_HONK, &buf);
}

/// C2S `create:train_collision` (`TrainCollisionPacket`).
pub fn handle_train_collision(_player: &Player, mut data: &[u8]) {
    let _ = data.get_i32_be();
    let _ = data.get_i32_be();
}

/// C2S `create:relocate_train` (`TrainRelocationPacket`).
pub fn handle_relocate_train(player: &Player, mut data: &[u8]) {
    let Some(train_id) = read_uuid_wire(&mut data) else {
        return;
    };
    let Ok(target_pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let world = player.world();
    let edge = graph::railways()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .find_edge_at(&world, target_pos);
    let Some((gid, e0, e1)) = edge else {
        return;
    };
    let (n1, n2) = {
        let mgr = graph::railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(g) = mgr.graphs.get(&gid) else {
            return;
        };
        let (Some(&a), Some(&b)) = (g.nodes_by_loc.get(&e0), g.nodes_by_loc.get(&e1)) else {
            return;
        };
        (a, b)
    };
    let mut st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(t) = st.trains.get_mut(&train_id) {
        t.graph_id = gid;
        t.derailed = false;
        let wp = target_pos.to_centered_f64();
        for c in &mut t.carriages {
            if let Some(ref mut b) = c.bogeys[0] {
                b.leading = TravellingPoint::new(n1, n2, 0.5, wp);
                b.trailing = TravellingPoint::new(n1, n2, 0.5, wp);
            }
        }
    }
}

/// C2S `create:configure_schedule` (`ScheduleEditPacket`).
pub fn handle_configure_schedule(player: &Player, data: &[u8]) {
    // Stores the raw schedule NBT onto the held `create:schedule` item.
    let slot = player.inventory.get_selected_slot() as usize;
    let held = player.inventory.get_stack(slot);
    if held.item.registry_key != "create:schedule" {
        return;
    }
    let Some(comp_id) = mods::data_component_type_id(super::TRAIN_SCHEDULE) else {
        return;
    };
    let mut sched = NbtCompound::new();
    sched.put_bool("Cyclic", !data.is_empty());
    let mut updated = held;
    updated.set_modded_component(comp_id, NbtTag::Compound(sched));
    player.inventory.set_stack(slot, updated);
}

// ---------------------------------------------------------------------------
// Train Persistence (inside `data/create_tracks.dat`)
// ---------------------------------------------------------------------------

pub(super) fn write_trains_nbt(_palette: &mut DimensionPalette) -> Vec<NbtTag> {
    let st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.trains
        .values()
        .map(|t| {
            let mut c = NbtCompound::new();
            c.put_uuid("Id", t.id);
            if let Some(owner) = t.owner {
                c.put_uuid("Owner", owner);
            }
            c.put_uuid("Graph", t.graph_id);
            c.put_bool("DoubleEnded", t.double_ended);
            c.put_double("Speed", t.speed);
            c.put_double("Throttle", t.throttle);
            c.put_int("Fuel", t.fuel);
            c.put_double("TargetSpeed", t.target_speed);
            c.put_string("IconType", t.icon.clone());
            c.put_int("MapColorIndex", t.map_color);
            c.put_string("Name", format!("{{\"text\":\"{}\"}}", t.name));
            if let Some(sid) = t.station_id {
                c.put_uuid("Station", sid);
            }
            c.put_bool("Backwards", t.backwards);
            c.put_bool("Derailed", t.derailed);
            let carriages: Vec<NbtTag> = t
                .carriages
                .iter()
                .map(|car| {
                    let mut cc = NbtCompound::new();
                    cc.put_int("Spacing", car.bogey_spacing);
                    inventory::write_block_pos(&mut cc, "Anchor", car.anchor);
                    let blk_tags: Vec<NbtTag> = car
                        .blocks
                        .iter()
                        .map(|(lp, st_id, _)| {
                            let mut b = NbtCompound::new();
                            inventory::write_block_pos(&mut b, "Pos", *lp);
                            b.put("State", block_state_to_nbt(*st_id));
                            NbtTag::Compound(b)
                        })
                        .collect();
                    cc.put("Blocks", NbtTag::List(blk_tags));
                    NbtTag::Compound(cc)
                })
                .collect();
            c.put("Carriages", NbtTag::List(carriages));
            NbtTag::Compound(c)
        })
        .collect()
}

pub(super) fn load_trains_nbt(list: &[NbtTag], _palette: &DimensionPalette) {
    let mut st = store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.trains.clear();
    for tag in list {
        let Some(c) = tag.extract_compound() else {
            continue;
        };
        let Some(id) = c.get_uuid("Id") else {
            continue;
        };
        let graph_id = c.get_uuid("Graph").unwrap_or_else(Uuid::nil);
        let mut carriages = Vec::new();
        for ctag in c.get_list("Carriages").unwrap_or(&[]) {
            let Some(cc) = ctag.extract_compound() else {
                continue;
            };
            let anchor =
                inventory::read_block_pos(cc, "Anchor").unwrap_or_else(|| BlockPos::new(0, 0, 0));
            let mut blocks = Vec::new();
            let mut controls_locals = Vec::new();
            let mut seats = Vec::new();
            for btag in cc.get_list("Blocks").unwrap_or(&[]) {
                if let Some(bc) = btag.extract_compound()
                    && let Some(lp) = inventory::read_block_pos(bc, "Pos")
                    && let Some(st_id) = bc.get_compound("State").and_then(nbt_to_block_state)
                {
                    let b = Block::from_state_id(st_id);
                    if b.name == station::CONTROLS {
                        controls_locals.push(lp);
                    } else if b.name.ends_with("_seat") {
                        seats.push(lp);
                    }
                    blocks.push((lp, st_id, None));
                }
            }
            carriages.push(Carriage {
                bogeys: [None, None],
                bogey_spacing: cc.get_int("Spacing").unwrap_or(0),
                blocks,
                controls_locals,
                seats,
                orientation: BlockDirection::North,
                anchor,
                entity_id: None,
            });
        }
        st.trains.insert(
            id,
            Train {
                id,
                owner: c.get_uuid("Owner"),
                graph_id,
                carriages,
                carriage_spacing: Vec::new(),
                double_ended: c.get_bool("DoubleEnded").unwrap_or(false),
                speed: c.get_double("Speed").unwrap_or(0.0),
                target_speed: c.get_double("TargetSpeed").unwrap_or(0.0),
                throttle: c.get_double("Throttle").unwrap_or(1.0),
                fuel: c.get_int("Fuel").unwrap_or(0),
                name: c.get_string("Name").unwrap_or("Train").to_owned(),
                icon: c
                    .get_string("IconType")
                    .unwrap_or("create:traditional")
                    .to_owned(),
                map_color: c.get_int("MapColorIndex").unwrap_or(0),
                station_id: c.get_uuid("Station"),
                backwards: c.get_bool("Backwards").unwrap_or(false),
                derailed: c.get_bool("Derailed").unwrap_or(false),
                schedule: None,
                sync_ticks: 0,
            },
        );
    }
}

/// Ensures `EntityType` import is used cleanly when referencing `CARRIAGE_CONTRAPTION_ENTITY`.
#[must_use]
pub fn is_carriage_contraption(entity_type: &EntityType) -> bool {
    entity_type.resource_name == CARRIAGE_CONTRAPTION_ENTITY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carriage_sync_data_encodes_single_bogey_with_fixed_i32_node_ids() {
        let p = TravellingPoint::new(10, 11, 2.5, Vector3::new(1.0, 64.0, 1.0));
        let bogey = CarriageBogey {
            block_id: 42,
            upside_down: false,
            bogey_data: NbtCompound::new(),
            leading: p.clone(),
            trailing: p,
        };
        let carriage = Carriage {
            bogeys: [Some(bogey), None],
            bogey_spacing: 0,
            blocks: Vec::new(),
            controls_locals: Vec::new(),
            seats: Vec::new(),
            orientation: BlockDirection::North,
            anchor: BlockPos::new(0, 64, 0),
            entity_id: None,
        };
        let bytes = carriage.encode_sync_data(true);
        // leading(1) + fallback(0) + 2*(isNull(0)+i32(10)+i32(11)+f32(2.5)) + isNull(1) + f32(0.0)
        // = 2 + 2*13 + 1 + 4 = 33 bytes
        assert_eq!(bytes.len(), 33);
        assert_eq!(bytes[0], 1);
        assert_eq!(bytes[1], 0);
        assert_eq!(bytes[2], 0);
        assert_eq!(&bytes[3..7], &10i32.to_be_bytes());
        assert_eq!(&bytes[7..11], &11i32.to_be_bytes());
        assert_eq!(bytes[28], 1);
    }
}
