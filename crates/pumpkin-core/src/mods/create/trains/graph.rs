//! Create's `TrackGraph`, `TrackNodeLocation`, `BezierConnection`, `TrackEdgePoint`
//! (`GlobalStation`, `SignalBoundary`, `TrackObserver`), `SignalEdgeGroup`,
//! `TrackGraphSyncPacket`, and `data/create_tracks.dat` persistence.
//!
//! Ported from `com.simibubi.create.content.trains.graph`, `signal`, and
//! `RailwaySavedData` (Create 6.0.10, MIT licensed).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Cursor, Read as _, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_nbt::{Nbt, deserializer::NbtReadHelperJava};
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use uuid::Uuid;

use super::track;
use crate::entity::player::Player;
use crate::mods::create::logistics::inventory;
use crate::mods::packets::write_block_pos;
use crate::net::ClientPlatform;
use crate::world::World;

/// S2C / C2S graph & signal packet channels (`AllPackets`).
pub const SYNC_RAIL_GRAPH: &str = "create:sync_rail_graph";
pub const TRACK_GRAPH_ROLL_CALL: &str = "create:track_graph_roll_call";
pub const TRACK_GRAPH_REQUEST: &str = "create:track_graph_request";
pub const SYNC_EDGE_GROUP: &str = "create:sync_edge_group";

/// Edge point type IDs (`EdgePointType`).
pub const POINT_STATION: &str = "create:station";
pub const POINT_SIGNAL: &str = "create:signal";
pub const POINT_OBSERVER: &str = "create:observer";

const DATA_VERSION_1_21_1: i32 = 3955;

/// `TrackNodeLocation`: doubled grid coordinates + vertical pixel offset + dimension.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackNodeLocation {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub y_offset_pixels: i32,
    pub dim: String,
}

impl TrackNodeLocation {
    #[must_use]
    pub fn from_world_pos(v: Vector3<f64>, dim: &str) -> Self {
        Self {
            x: (v.x * 2.0).round() as i32,
            y: (v.y.floor() as i32) * 2,
            z: (v.z * 2.0).round() as i32,
            y_offset_pixels: 0,
            dim: dim.to_owned(),
        }
    }

    #[must_use]
    pub fn to_world_pos(&self) -> Vector3<f64> {
        Vector3::new(
            f64::from(self.x) / 2.0,
            f64::from(self.y) / 2.0 + f64::from(self.y_offset_pixels) / 16.0,
            f64::from(self.z) / 2.0,
        )
    }

    /// `TrackNodeLocation.send`: `VarInt(x), i16(y), VarInt(z), VarInt(yo), VarInt(dimIdx)`.
    pub fn write_wire(&self, buf: &mut Vec<u8>, palette: &DimensionPalette) {
        let _ = buf.write_var_int(&VarInt(self.x));
        let _ = buf.write_i16_be(self.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
        let _ = buf.write_var_int(&VarInt(self.z));
        let _ = buf.write_var_int(&VarInt(self.y_offset_pixels));
        let _ = buf.write_var_int(&VarInt(palette.index_of(&self.dim)));
    }

    #[must_use]
    pub fn write_nbt(&self, palette: &DimensionPalette) -> NbtCompound {
        let mut c = NbtCompound::new();
        inventory::write_block_pos(&mut c, "Pos", BlockPos::new(self.x, self.y, self.z));
        c.put_int("D", palette.index_of(&self.dim));
        if self.y_offset_pixels != 0 {
            c.put_int("YO", self.y_offset_pixels);
        }
        c
    }

    #[must_use]
    pub fn read_nbt(nbt: &NbtCompound, palette: &DimensionPalette) -> Option<Self> {
        let p = inventory::read_block_pos(nbt, "Pos")?;
        let d_idx = nbt.get_int("D").unwrap_or(0);
        let yo = nbt.get_int("YO").unwrap_or(0);
        Some(Self {
            x: p.0.x,
            y: p.0.y,
            z: p.0.z,
            y_offset_pixels: yo,
            dim: palette.name_of(d_idx).to_owned(),
        })
    }
}

/// `DimensionPalette`: maps dimension resource locations to compact indices.
#[derive(Debug, Clone, Default)]
pub struct DimensionPalette {
    dims: Vec<String>,
}

impl DimensionPalette {
    pub fn register(&mut self, dim: &str) -> i32 {
        if let Some(idx) = self.dims.iter().position(|d| d == dim) {
            idx as i32
        } else {
            let idx = self.dims.len() as i32;
            self.dims.push(dim.to_owned());
            idx
        }
    }

    #[must_use]
    pub fn index_of(&self, dim: &str) -> i32 {
        self.dims
            .iter()
            .position(|d| d == dim)
            .map_or(0, |i| i as i32)
    }

    #[must_use]
    pub fn name_of(&self, idx: i32) -> &str {
        self.dims
            .get(idx.max(0) as usize)
            .map_or("minecraft:overworld", String::as_str)
    }

    /// `DimensionPalette.send`: fixed `i32` length + `ResourceLocation` strings!
    pub fn write_wire(&self, buf: &mut Vec<u8>) {
        let _ = buf.write_i32_be(self.dims.len() as i32);
        for d in &self.dims {
            let _ = buf.write_string(d);
        }
    }

    #[must_use]
    pub fn write_nbt(&self) -> Vec<NbtTag> {
        self.dims
            .iter()
            .map(|d| {
                let mut c = NbtCompound::new();
                c.put_string("Id", d.clone());
                NbtTag::Compound(c)
            })
            .collect()
    }

    #[must_use]
    pub fn read_nbt(list: &[NbtTag]) -> Self {
        let mut p = Self::default();
        for tag in list {
            if let Some(c) = tag.extract_compound()
                && let Some(id) = c.get_string("Id")
            {
                p.register(id);
            }
        }
        p
    }
}

/// `BezierConnection`: a curved track segment joining two `create:track` endpoints.
#[derive(Debug, Clone)]
pub struct BezierConnection {
    pub be_positions: [BlockPos; 2],
    pub starts: [Vector3<f64>; 2],
    pub axes: [Vector3<f64>; 2],
    pub normals: [Vector3<f64>; 2],
    pub primary: bool,
    pub has_girder: bool,
    pub material: String,
    pub smoothing: Option<[i32; 2]>,
}

impl BezierConnection {
    /// Returns the partner endpoint's swapped view (`Primary = false`).
    #[must_use]
    pub fn secondary(&self) -> Self {
        Self {
            be_positions: [self.be_positions[1], self.be_positions[0]],
            starts: [self.starts[1], self.starts[0]],
            axes: [self.axes[1], self.axes[0]],
            normals: [self.normals[1], self.normals[0]],
            primary: false,
            has_girder: self.has_girder,
            material: self.material.clone(),
            smoothing: self.smoothing.map(|[a, b]| [b, a]),
        }
    }

    /// Evaluates the cubic Bezier curve at `t in [0, 1]`.
    #[must_use]
    pub fn position_at(&self, t: f64) -> Vector3<f64> {
        let p0 = self.starts[0];
        let p3 = self.starts[1];
        let chord = ((p3.x - p0.x).powi(2) + (p3.y - p0.y).powi(2) + (p3.z - p0.z).powi(2)).sqrt();
        let handle = (chord * 0.45).max(0.5);
        let p1 = p0 + self.axes[0] * handle;
        let p2 = p3 + self.axes[1] * handle;
        let u = 1.0 - t;
        let b0 = u * u * u;
        let b1 = 3.0 * u * u * t;
        let b2 = 3.0 * u * t * t;
        let b3 = t * t * t;
        Vector3::new(
            p0.x * b0 + p1.x * b1 + p2.x * b2 + p3.x * b3,
            p0.y * b0 + p1.y * b1 + p2.y * b2 + p3.y * b3,
            p0.z * b0 + p1.z * b1 + p2.z * b2 + p3.z * b3,
        )
    }

    /// Approximate arc length of the Bezier curve.
    #[must_use]
    pub fn length(&self) -> f64 {
        let mut len = 0.0;
        let mut prev = self.position_at(0.0);
        for i in 1..=16 {
            let cur = self.position_at(f64::from(i) / 16.0);
            len += ((cur.x - prev.x).powi(2) + (cur.y - prev.y).powi(2) + (cur.z - prev.z).powi(2))
                .sqrt();
            prev = cur;
        }
        len.max(0.5)
    }

    /// Writes `BezierConnection` NBT relative to `origin` (use `BlockPos::new(0,0,0)` for world).
    #[must_use]
    pub fn write_nbt(&self, origin: BlockPos) -> NbtCompound {
        let mut c = NbtCompound::new();
        c.put_bool("Girder", self.has_girder);
        c.put_bool("Primary", self.primary);
        let pos_pair = vec![
            wrap_pos(BlockPos(self.be_positions[0].0 - origin.0)),
            wrap_pos(BlockPos(self.be_positions[1].0 - origin.0)),
        ];
        c.put("Positions", NbtTag::List(pos_pair));
        let orig_f = origin.0.to_f64();
        c.put(
            "Starts",
            NbtTag::List(vec![
                wrap_vec3(self.starts[0] - orig_f),
                wrap_vec3(self.starts[1] - orig_f),
            ]),
        );
        c.put(
            "Axes",
            NbtTag::List(vec![wrap_vec3(self.axes[0]), wrap_vec3(self.axes[1])]),
        );
        c.put(
            "Normals",
            NbtTag::List(vec![wrap_vec3(self.normals[0]), wrap_vec3(self.normals[1])]),
        );
        c.put_string("Material", self.material.clone());
        if let Some([s0, s1]) = self.smoothing {
            c.put("Smoothing", NbtTag::List(vec![wrap_int(s0), wrap_int(s1)]));
        }
        c
    }

    #[must_use]
    pub fn read_nbt(nbt: &NbtCompound, origin: BlockPos) -> Option<Self> {
        let pos_list = nbt.get_list("Positions")?;
        if pos_list.len() < 2 {
            return None;
        }
        let p0 = unwrap_pos(pos_list[0].extract_compound()?)?;
        let p1 = unwrap_pos(pos_list[1].extract_compound()?)?;
        let starts_list = nbt.get_list("Starts")?;
        let axes_list = nbt.get_list("Axes")?;
        let normals_list = nbt.get_list("Normals")?;
        if starts_list.len() < 2 || axes_list.len() < 2 || normals_list.len() < 2 {
            return None;
        }
        let orig_f = origin.0.to_f64();
        let s0 = unwrap_vec3(starts_list[0].extract_compound()?)? + orig_f;
        let s1 = unwrap_vec3(starts_list[1].extract_compound()?)? + orig_f;
        let a0 = unwrap_vec3(axes_list[0].extract_compound()?)?;
        let a1 = unwrap_vec3(axes_list[1].extract_compound()?)?;
        let n0 = unwrap_vec3(normals_list[0].extract_compound()?)?;
        let n1 = unwrap_vec3(normals_list[1].extract_compound()?)?;
        let smoothing = nbt.get_list("Smoothing").and_then(|l| {
            if l.len() >= 2 {
                Some([
                    l[0].extract_compound()?.get_int("V")?,
                    l[1].extract_compound()?.get_int("V")?,
                ])
            } else {
                None
            }
        });
        Some(Self {
            be_positions: [BlockPos(p0.0 + origin.0), BlockPos(p1.0 + origin.0)],
            starts: [s0, s1],
            axes: [a0, a1],
            normals: [n0, n1],
            primary: nbt.get_bool("Primary").unwrap_or(true),
            has_girder: nbt.get_bool("Girder").unwrap_or(false),
            material: nbt
                .get_string("Material")
                .unwrap_or("create:andesite")
                .to_owned(),
            smoothing,
        })
    }

    /// `BezierConnection.write(FriendlyByteBuf)` (world coords!).
    pub fn write_wire(&self, buf: &mut Vec<u8>) {
        let _ = write_block_pos(buf, self.be_positions[0]);
        let _ = write_block_pos(buf, self.be_positions[1]);
        write_vec3_wire(buf, self.starts[0]);
        write_vec3_wire(buf, self.starts[1]);
        write_vec3_wire(buf, self.axes[0]);
        write_vec3_wire(buf, self.axes[1]);
        write_vec3_wire(buf, self.normals[0]);
        write_vec3_wire(buf, self.normals[1]);
        let _ = buf.write_bool(self.primary);
        let _ = buf.write_bool(self.has_girder);
        let _ = buf.write_string(&self.material);
        if let Some([s0, s1]) = self.smoothing {
            let _ = buf.write_bool(true);
            let _ = buf.write_var_int(&VarInt(s0));
            let _ = buf.write_var_int(&VarInt(s1));
        } else {
            let _ = buf.write_bool(false);
        }
    }
}

fn wrap_pos(p: BlockPos) -> NbtTag {
    let mut c = NbtCompound::new();
    inventory::write_block_pos(&mut c, "Pos", p);
    NbtTag::Compound(c)
}

fn unwrap_pos(c: &NbtCompound) -> Option<BlockPos> {
    inventory::read_block_pos(c, "Pos")
}

pub(super) fn write_vec3_list(v: Vector3<f64>) -> NbtTag {
    NbtTag::List(vec![
        NbtTag::Double(v.x),
        NbtTag::Double(v.y),
        NbtTag::Double(v.z),
    ])
}

pub(super) fn read_vec3_list(list: &[NbtTag]) -> Option<Vector3<f64>> {
    if list.len() < 3 {
        return None;
    }
    Some(Vector3::new(
        list[0].extract_double()?,
        list[1].extract_double()?,
        list[2].extract_double()?,
    ))
}

fn wrap_vec3(v: Vector3<f64>) -> NbtTag {
    let mut c = NbtCompound::new();
    c.put("V", write_vec3_list(v));
    NbtTag::Compound(c)
}

fn unwrap_vec3(c: &NbtCompound) -> Option<Vector3<f64>> {
    read_vec3_list(c.get_list("V")?)
}

fn wrap_int(v: i32) -> NbtTag {
    let mut c = NbtCompound::new();
    c.put_int("V", v);
    NbtTag::Compound(c)
}

pub(super) fn write_vec3_wire(buf: &mut Vec<u8>, v: Vector3<f64>) {
    let _ = buf.write_f64_be(v.x);
    let _ = buf.write_f64_be(v.y);
    let _ = buf.write_f64_be(v.z);
}

pub(super) fn write_uuid_wire(buf: &mut Vec<u8>, id: Uuid) {
    let (msb, lsb) = id.as_u64_pair();
    let _ = buf.write_i64_be(msb as i64);
    let _ = buf.write_i64_be(lsb as i64);
}

pub(super) fn read_uuid_wire(data: &mut &[u8]) -> Option<Uuid> {
    let msb = data.get_i64_be().ok()? as u64;
    let lsb = data.get_i64_be().ok()? as u64;
    Some(Uuid::from_u64_pair(msb, lsb))
}

// ---------------------------------------------------------------------------
// TrackGraph, Nodes, Edges, Edge Points & Signal Groups
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TrackNode {
    pub net_id: i32,
    pub loc: TrackNodeLocation,
    pub normal: Vector3<f64>,
}

#[derive(Debug, Clone)]
pub struct TrackEdge {
    pub node1: i32,
    pub node2: i32,
    pub material: String,
    pub turn: Option<BezierConnection>,
    pub signal_group: Option<Uuid>,
    pub edge_points: Vec<Uuid>,
}

impl TrackEdge {
    #[must_use]
    pub fn length(&self, n1: &TrackNode, n2: &TrackNode) -> f64 {
        self.turn.as_ref().map_or_else(
            || {
                let a = n1.loc.to_world_pos();
                let b = n2.loc.to_world_pos();
                ((b.x - a.x).powi(2) + (b.y - a.y).powi(2) + (b.z - a.z).powi(2))
                    .sqrt()
                    .max(0.5)
            },
            BezierConnection::length,
        )
    }

    #[must_use]
    pub fn position_at(&self, n1: &TrackNode, n2: &TrackNode, t: f64) -> Vector3<f64> {
        let t = t.clamp(0.0, 1.0);
        self.turn.as_ref().map_or_else(
            || {
                let a = n1.loc.to_world_pos();
                let b = n2.loc.to_world_pos();
                Vector3::new(
                    a.x + (b.x - a.x) * t,
                    a.y + (b.y - a.y) * t,
                    a.z + (b.z - a.z) * t,
                )
            },
            |bez| bez.position_at(t),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalType {
    Entry,
    Cross,
}

impl SignalType {
    #[must_use]
    pub const fn nbt_name(self) -> &'static str {
        match self {
            Self::Entry => "ENTRY_SIGNAL",
            Self::Cross => "CROSS_SIGNAL",
        }
    }

    #[must_use]
    pub const fn prop_name(self) -> &'static str {
        match self {
            Self::Entry => "entry_signal",
            Self::Cross => "cross_signal",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalState {
    Red,
    Yellow,
    Green,
    Invalid,
}

impl SignalState {
    #[must_use]
    pub const fn nbt_name(self) -> &'static str {
        match self {
            Self::Red => "RED",
            Self::Yellow => "YELLOW",
            Self::Green => "GREEN",
            Self::Invalid => "INVALID",
        }
    }

    #[must_use]
    pub fn from_nbt(s: &str) -> Self {
        match s {
            "RED" => Self::Red,
            "YELLOW" => Self::Yellow,
            "GREEN" => Self::Green,
            _ => Self::Invalid,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GlobalPackagePort {
    pub address: String,
    pub pos: BlockPos,
    pub primed: bool,
}

#[derive(Clone)]
pub enum EdgePointData {
    Station {
        name: String,
        assembling: bool,
        be_pos: BlockPos,
        be_dim: String,
        ports: HashMap<BlockPos, GlobalPackagePort>,
    },
    Signal {
        groups: [Option<Uuid>; 2],
        types: [SignalType; 2],
        states: [SignalState; 2],
        forced_red: [bool; 2],
    },
    Observer {
        be_pos: BlockPos,
        be_dim: String,
        filter: ItemStack,
        activated: i32,
        current_train: Option<Uuid>,
    },
}

#[derive(Clone)]
pub struct TrackEdgePoint {
    pub id: Uuid,
    pub edge: [TrackNodeLocation; 2],
    pub position: f64,
    pub data: EdgePointData,
}

impl TrackEdgePoint {
    #[must_use]
    pub const fn type_id(&self) -> &'static str {
        match self.data {
            EdgePointData::Station { .. } => POINT_STATION,
            EdgePointData::Signal { .. } => POINT_SIGNAL,
            EdgePointData::Observer { .. } => POINT_OBSERVER,
        }
    }

    pub fn write_wire(&self, buf: &mut Vec<u8>, palette: &DimensionPalette) {
        let _ = buf.write_string(self.type_id());
        write_uuid_wire(buf, self.id);
        self.edge[0].write_wire(buf, palette);
        self.edge[1].write_wire(buf, palette);
        let _ = buf.write_f64_be(self.position);
        match &self.data {
            EdgePointData::Station {
                name,
                assembling,
                be_pos,
                ..
            } => {
                let _ = buf.write_string(name);
                let _ = buf.write_bool(*assembling);
                let _ = buf.write_bool(true);
                let _ = write_block_pos(buf, *be_pos);
            }
            EdgePointData::Signal { groups, .. } => {
                for g in groups {
                    if let Some(uid) = g {
                        let _ = buf.write_bool(true);
                        write_uuid_wire(buf, *uid);
                    } else {
                        let _ = buf.write_bool(false);
                    }
                }
            }
            EdgePointData::Observer { .. } => {}
        }
    }
}

#[derive(Debug, Clone)]
pub struct SignalEdgeGroup {
    pub id: Uuid,
    pub color: u8,
    pub fallback: bool,
    pub occupied_by: HashSet<Uuid>,
}

/// One connected railway network graph (`TrackGraph`).
#[derive(Clone)]
pub struct TrackGraph {
    pub id: Uuid,
    pub net_id: i32,
    pub color: i32,
    pub next_node_id: i32,
    pub nodes_by_loc: HashMap<TrackNodeLocation, i32>,
    pub nodes: HashMap<i32, TrackNode>,
    pub edges: HashMap<(i32, i32), TrackEdge>,
    pub points: HashMap<Uuid, TrackEdgePoint>,
}

impl TrackGraph {
    #[must_use]
    pub fn new(net_id: i32) -> Self {
        Self {
            id: Uuid::new_v4(),
            net_id,
            color: 0x00FF_AA00,
            next_node_id: 1,
            nodes_by_loc: HashMap::new(),
            nodes: HashMap::new(),
            edges: HashMap::new(),
            points: HashMap::new(),
        }
    }

    pub fn get_or_add_node(&mut self, loc: TrackNodeLocation, normal: Vector3<f64>) -> i32 {
        if let Some(&id) = self.nodes_by_loc.get(&loc) {
            return id;
        }
        let id = self.next_node_id;
        self.next_node_id += 1;
        self.nodes_by_loc.insert(loc.clone(), id);
        self.nodes.insert(
            id,
            TrackNode {
                net_id: id,
                loc,
                normal,
            },
        );
        id
    }

    pub fn connect(&mut self, n1: i32, n2: i32, material: &str, turn: Option<BezierConnection>) {
        if n1 == n2 {
            return;
        }
        let rev_turn = turn.as_ref().map(BezierConnection::secondary);
        self.edges.entry((n1, n2)).or_insert_with(|| TrackEdge {
            node1: n1,
            node2: n2,
            material: material.to_owned(),
            turn,
            signal_group: None,
            edge_points: Vec::new(),
        });
        self.edges.entry((n2, n1)).or_insert_with(|| TrackEdge {
            node1: n2,
            node2: n1,
            material: material.to_owned(),
            turn: rev_turn,
            signal_group: None,
            edge_points: Vec::new(),
        });
    }

    pub fn add_point(&mut self, point: TrackEdgePoint) {
        let pid = point.id;
        if let (Some(&n1), Some(&n2)) = (
            self.nodes_by_loc.get(&point.edge[0]),
            self.nodes_by_loc.get(&point.edge[1]),
        ) {
            if let Some(e) = self.edges.get_mut(&(n1, n2))
                && !e.edge_points.contains(&pid)
            {
                e.edge_points.push(pid);
            }
            if let Some(e) = self.edges.get_mut(&(n2, n1))
                && !e.edge_points.contains(&pid)
            {
                e.edge_points.push(pid);
            }
        }
        self.points.insert(pid, point);
    }

    pub fn remove_point(&mut self, id: Uuid) -> Option<TrackEdgePoint> {
        for edge in self.edges.values_mut() {
            edge.edge_points.retain(|&p| p != id);
        }
        self.points.remove(&id)
    }

    #[must_use]
    pub fn checksum(&self) -> i32 {
        self.nodes
            .keys()
            .fold(0i32, |acc, &id| acc.wrapping_add(id))
    }

    #[must_use]
    pub fn neighbors_of(&self, node_id: i32) -> Vec<i32> {
        self.edges
            .keys()
            .filter_map(|&(a, b)| (a == node_id).then_some(b))
            .collect()
    }
}

/// Global railway state (`GlobalRailwayManager` / `Create.RAILWAYS`).
pub struct RailwayManager {
    pub graphs: HashMap<Uuid, TrackGraph>,
    pub signal_groups: HashMap<Uuid, SignalEdgeGroup>,
    pub next_graph_net_id: i32,
    pub dirty: bool,
}

impl Default for RailwayManager {
    fn default() -> Self {
        Self {
            graphs: HashMap::new(),
            signal_groups: HashMap::new(),
            next_graph_net_id: 1,
            dirty: false,
        }
    }
}

impl RailwayManager {
    /// Finds the graph containing `loc`, or creates a fresh graph with a fallback signal group.
    pub fn graph_for_or_create(&mut self, locs: &[TrackNodeLocation]) -> Uuid {
        let mut found: Vec<Uuid> = Vec::new();
        for (gid, g) in &self.graphs {
            if locs.iter().any(|l| g.nodes_by_loc.contains_key(l)) {
                found.push(*gid);
            }
        }
        if let Some(&primary) = found.first() {
            // Merge any secondary graphs into `primary`.
            for secondary in found.into_iter().skip(1) {
                self.merge_graphs(primary, secondary);
            }
            return primary;
        }
        let net_id = self.next_graph_net_id;
        self.next_graph_net_id += 1;
        let g = TrackGraph::new(net_id);
        let gid = g.id;
        self.graphs.insert(gid, g);
        self.signal_groups.insert(
            gid,
            SignalEdgeGroup {
                id: gid,
                color: (net_id.unsigned_abs() % 9) as u8,
                fallback: true,
                occupied_by: HashSet::new(),
            },
        );
        self.dirty = true;
        gid
    }

    fn merge_graphs(&mut self, into: Uuid, from: Uuid) {
        if into == from {
            return;
        }
        let Some(other) = self.graphs.remove(&from) else {
            return;
        };
        let Some(dst) = self.graphs.get_mut(&into) else {
            return;
        };
        let mut remap = HashMap::new();
        for (old_id, node) in other.nodes {
            let new_id = dst.get_or_add_node(node.loc, node.normal);
            remap.insert(old_id, new_id);
        }
        for ((a, b), edge) in other.edges {
            if let (Some(&na), Some(&nb)) = (remap.get(&a), remap.get(&b)) {
                dst.connect(na, nb, &edge.material, edge.turn);
            }
        }
        for (_, pt) in other.points {
            dst.add_point(pt);
        }
        self.signal_groups.remove(&from);
        self.dirty = true;
    }

    /// Finds `(graph_id, node1, node2)` for an edge near `track_pos`.
    #[must_use]
    pub fn find_edge_at(
        &self,
        world: &World,
        track_pos: BlockPos,
    ) -> Option<(Uuid, TrackNodeLocation, TrackNodeLocation)> {
        let state = world.get_block_state_id(&track_pos);
        let dim = world.dimension.minecraft_name;
        let endpoints = track::track_endpoints(track_pos, state, dim);
        let (a, b) = endpoints.first()?;
        for (gid, g) in &self.graphs {
            if let (Some(&n1), Some(&n2)) = (g.nodes_by_loc.get(a), g.nodes_by_loc.get(b))
                && g.edges.contains_key(&(n1, n2))
            {
                return Some((*gid, a.clone(), b.clone()));
            }
        }
        None
    }
}

static RAILWAYS: OnceLock<Mutex<RailwayManager>> = OnceLock::new();

pub fn railways() -> &'static Mutex<RailwayManager> {
    RAILWAYS.get_or_init(|| Mutex::new(RailwayManager::default()))
}

// ---------------------------------------------------------------------------
// Track Propagation (`TrackPropagator.onRailAdded` / `onRailRemoved`)
// ---------------------------------------------------------------------------

/// Registers track nodes & edges for `pos` (and any Bezier connections on its BE)
/// and syncs the updated graph to all players.
pub fn propagate_rail_added(world: &Arc<World>, pos: BlockPos) {
    let state = world.get_block_state_id(&pos);
    if Block::from_state_id(state).name != track::TRACK {
        return;
    }
    let dim = world.dimension.minecraft_name;
    let pairs = track::track_endpoints(pos, state, dim);
    let normal = track::track_normal(state);

    let curves: Vec<BezierConnection> = track::track_be_at(world, &pos)
        .map(|be| be.primary_connections())
        .unwrap_or_default();

    let mut all_locs: Vec<TrackNodeLocation> = Vec::new();
    for (a, b) in &pairs {
        all_locs.push(a.clone());
        all_locs.push(b.clone());
    }
    for c in &curves {
        all_locs.push(TrackNodeLocation::from_world_pos(c.starts[0], dim));
        all_locs.push(TrackNodeLocation::from_world_pos(c.starts[1], dim));
    }
    if all_locs.is_empty() {
        return;
    }

    let (graph_snapshot, groups_snapshot) = {
        let mut mgr = railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let gid = mgr.graph_for_or_create(&all_locs);
        if let Some(g) = mgr.graphs.get_mut(&gid) {
            for (a, b) in pairs {
                let n1 = g.get_or_add_node(a, normal);
                let n2 = g.get_or_add_node(b, normal);
                g.connect(n1, n2, "create:andesite", None);
            }
            for c in curves {
                let la = TrackNodeLocation::from_world_pos(c.starts[0], dim);
                let lb = TrackNodeLocation::from_world_pos(c.starts[1], dim);
                let n1 = g.get_or_add_node(la, c.normals[0]);
                let n2 = g.get_or_add_node(lb, c.normals[1]);
                let mat = c.material.clone();
                g.connect(n1, n2, &mat, Some(c));
            }
        }
        mgr.dirty = true;
        (
            mgr.graphs.get(&gid).cloned(),
            mgr.signal_groups.values().cloned().collect::<Vec<_>>(),
        )
    };

    if let Some(g) = graph_snapshot {
        broadcast_graph_sync(world, &g, true);
        broadcast_signal_groups(world, &groups_snapshot, true);
    }
}

enum GraphDelta {
    Updated(Box<TrackGraph>),
    Deleted(Uuid, i32),
}

/// Removes track edges contributed by `pos` and syncs the updated graph.
pub fn propagate_rail_removed(world: &Arc<World>, pos: BlockPos, old_state: BlockStateId) {
    let dim = world.dimension.minecraft_name;
    let pairs = track::track_endpoints(pos, old_state, dim);
    if pairs.is_empty() {
        return;
    }
    let updated: Vec<GraphDelta> = {
        let mut mgr = railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        let gids: Vec<Uuid> = mgr.graphs.keys().copied().collect();
        for gid in gids {
            let mut touched = false;
            if let Some(g) = mgr.graphs.get_mut(&gid) {
                for (a, b) in &pairs {
                    if let (Some(&n1), Some(&n2)) = (g.nodes_by_loc.get(a), g.nodes_by_loc.get(b))
                        && (g.edges.remove(&(n1, n2)).is_some()
                            | g.edges.remove(&(n2, n1)).is_some())
                    {
                        touched = true;
                    }
                }
                if touched {
                    // Prune isolated nodes with zero incident edges.
                    let mut connected = HashSet::new();
                    for &(a, b) in g.edges.keys() {
                        connected.insert(a);
                        connected.insert(b);
                    }
                    let isolated: Vec<i32> = g
                        .nodes
                        .keys()
                        .copied()
                        .filter(|id| !connected.contains(id))
                        .collect();
                    for id in isolated {
                        if let Some(node) = g.nodes.remove(&id) {
                            g.nodes_by_loc.remove(&node.loc);
                        }
                    }
                }
            }
            if touched {
                mgr.dirty = true;
                let empty = mgr.graphs.get(&gid).is_none_or(|g| g.nodes.is_empty());
                if empty {
                    if let Some(dead) = mgr.graphs.remove(&gid) {
                        mgr.signal_groups.remove(&gid);
                        out.push(GraphDelta::Deleted(dead.id, dead.net_id));
                    }
                } else if let Some(g) = mgr.graphs.get(&gid) {
                    out.push(GraphDelta::Updated(Box::new(g.clone())));
                }
            }
        }
        out
    };
    for delta in updated {
        match delta {
            GraphDelta::Updated(g) => broadcast_graph_sync(world, &g, true),
            GraphDelta::Deleted(gid, net_id) => broadcast_graph_delete(world, gid, net_id),
        }
    }
}

// ---------------------------------------------------------------------------
// Wire Packet Encoding (`TrackGraphSyncPacket`, `SignalEdgeGroupPacket`, RollCall)
// ---------------------------------------------------------------------------

/// Encodes `TrackGraphSyncPacket` (`create:sync_rail_graph`) for a full graph snapshot.
#[must_use]
pub fn encode_graph_sync_full(graph: &TrackGraph, full_wipe: bool) -> Vec<u8> {
    let mut palette = DimensionPalette::default();
    for node in graph.nodes.values() {
        palette.register(&node.loc.dim);
    }
    for pt in graph.points.values() {
        palette.register(&pt.edge[0].dim);
        palette.register(&pt.edge[1].dim);
    }

    let mut buf = Vec::with_capacity(256);
    write_uuid_wire(&mut buf, graph.id);
    let _ = buf.write_i32_be(graph.net_id);
    let _ = buf.write_bool(false); // packetDeletesGraph
    let _ = buf.write_bool(full_wipe);

    palette.write_wire(&mut buf);

    // removedNodes: 0
    let _ = buf.write_var_int(&VarInt(0));

    // addedNodes
    let _ = buf.write_var_int(&VarInt(graph.nodes.len() as i32));
    for node in graph.nodes.values() {
        let _ = buf.write_var_int(&VarInt(node.net_id));
        node.loc.write_wire(&mut buf, &palette);
        write_vec3_wire(&mut buf, node.normal);
    }

    // addedEdges (send one undirected edge per pair a < b)
    let unique_edges: Vec<&TrackEdge> =
        graph.edges.values().filter(|e| e.node1 < e.node2).collect();
    let _ = buf.write_var_int(&VarInt(unique_edges.len() as i32));
    for edge in &unique_edges {
        let _ = buf.write_var_int(&VarInt(edge.node1));
        let _ = buf.write_var_int(&VarInt(edge.node2));
        let _ = buf.write_string(&edge.material);
        if let Some(ref turn) = edge.turn {
            let _ = buf.write_bool(true);
            turn.write_wire(&mut buf);
        } else {
            let _ = buf.write_bool(false);
        }
    }

    // addedEdgePoints
    let _ = buf.write_var_int(&VarInt(graph.points.len() as i32));
    for pt in graph.points.values() {
        pt.write_wire(&mut buf, &palette);
    }

    // removedEdgePoints: 0
    let _ = buf.write_var_int(&VarInt(0));

    // updatedEdgeData (NOTE: node1/node2 are FIXED i32 per Create spec!)
    let _ = buf.write_var_int(&VarInt(unique_edges.len() as i32));
    for edge in &unique_edges {
        let _ = buf.write_i32_be(edge.node1);
        let _ = buf.write_i32_be(edge.node2);
        if let Some(sg) = edge.signal_group {
            let _ = buf.write_var_int(&VarInt(2)); // GROUP
            let _ = buf.write_var_int(&VarInt((1 + edge.edge_points.len()) as i32));
            write_uuid_wire(&mut buf, sg);
        } else {
            let _ = buf.write_var_int(&VarInt(1)); // PASSIVE_GROUP (resolves to graph.id)
            let _ = buf.write_var_int(&VarInt(edge.edge_points.len() as i32));
        }
        for &pid in &edge.edge_points {
            write_uuid_wire(&mut buf, pid);
        }
    }

    // splitSubGraphs: 0
    let _ = buf.write_var_int(&VarInt(0));
    buf
}

#[must_use]
pub fn encode_graph_delete(graph_id: Uuid, net_id: i32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(22);
    write_uuid_wire(&mut buf, graph_id);
    let _ = buf.write_i32_be(net_id);
    let _ = buf.write_bool(true);
    let _ = buf.write_bool(false);
    buf
}

#[must_use]
pub fn encode_signal_groups(groups: &[SignalEdgeGroup], add: bool) -> Vec<u8> {
    let mut buf = Vec::with_capacity(16 + groups.len() * 18);
    let _ = buf.write_var_int(&VarInt(groups.len() as i32));
    for g in groups {
        write_uuid_wire(&mut buf, g.id);
    }
    let _ = buf.write_var_int(&VarInt(groups.len() as i32));
    for g in groups {
        let _ = buf.write_var_int(&VarInt(i32::from(g.color)));
    }
    let _ = buf.write_bool(add);
    buf
}

#[must_use]
pub fn encode_roll_call(graphs: &[&TrackGraph]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + graphs.len() * 8);
    let _ = buf.write_var_int(&VarInt(graphs.len() as i32));
    for g in graphs {
        let _ = buf.write_var_int(&VarInt(g.net_id));
        let _ = buf.write_i32_be(g.checksum());
    }
    buf
}

pub fn send_custom_to_player(player: &Player, channel: &str, payload: &[u8]) {
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(channel)
    {
        let packet = CCustomPayload::new(channel, payload);
        if let Ok(bytes) = client.serialize_packet(&packet) {
            client.try_enqueue_packet(bytes);
        }
    }
}

pub fn broadcast_custom(world: &World, channel: &str, payload: &[u8]) {
    for player in world.players.load().iter() {
        send_custom_to_player(player, channel, payload);
    }
}

pub fn broadcast_graph_sync(world: &World, graph: &TrackGraph, full_wipe: bool) {
    let payload = encode_graph_sync_full(graph, full_wipe);
    broadcast_custom(world, SYNC_RAIL_GRAPH, &payload);
}

pub fn broadcast_graph_delete(world: &World, graph_id: Uuid, net_id: i32) {
    let payload = encode_graph_delete(graph_id, net_id);
    broadcast_custom(world, SYNC_RAIL_GRAPH, &payload);
}

pub fn broadcast_signal_groups(world: &World, groups: &[SignalEdgeGroup], add: bool) {
    if groups.is_empty() {
        return;
    }
    let payload = encode_signal_groups(groups, add);
    broadcast_custom(world, SYNC_EDGE_GROUP, &payload);
}

/// Sends every track graph and signal edge group to `player` on login.
pub fn sync_all_to_player(player: &Player) {
    let (graphs, groups) = {
        let mgr = railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            mgr.graphs.values().cloned().collect::<Vec<_>>(),
            mgr.signal_groups.values().cloned().collect::<Vec<_>>(),
        )
    };
    for g in &graphs {
        let payload = encode_graph_sync_full(g, true);
        send_custom_to_player(player, SYNC_RAIL_GRAPH, &payload);
    }
    if !groups.is_empty() {
        let payload = encode_signal_groups(&groups, true);
        send_custom_to_player(player, SYNC_EDGE_GROUP, &payload);
    }
    let refs: Vec<&TrackGraph> = graphs.iter().collect();
    if !refs.is_empty() {
        let rc = encode_roll_call(&refs);
        send_custom_to_player(player, TRACK_GRAPH_ROLL_CALL, &rc);
    }
}

/// C2S `create:track_graph_request` (`TrackGraphRequestPacket`: fixed `i32 netId`).
pub fn handle_track_graph_request(player: &Player, mut data: &[u8]) {
    let Ok(net_id) = data.get_i32_be() else {
        return;
    };
    let found = {
        let mgr = railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.graphs.values().find(|g| g.net_id == net_id).cloned()
    };
    if let Some(g) = found {
        let payload = encode_graph_sync_full(&g, true);
        send_custom_to_player(player, SYNC_RAIL_GRAPH, &payload);
    }
}

/// Shortest path of node IDs from `start` to `goal` within `graph` (BFS).
#[must_use]
pub fn find_node_path(graph: &TrackGraph, start: i32, goal: i32) -> Option<Vec<i32>> {
    if start == goal {
        return Some(vec![start]);
    }
    let mut visited = HashSet::from([start]);
    let mut prev: HashMap<i32, i32> = HashMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(cur) = queue.pop_front() {
        for next in graph.neighbors_of(cur) {
            if !visited.insert(next) {
                continue;
            }
            prev.insert(next, cur);
            if next == goal {
                let mut path = vec![goal];
                let mut back = goal;
                while let Some(&p) = prev.get(&back) {
                    path.push(p);
                    back = p;
                }
                path.reverse();
                return Some(path);
            }
            queue.push_back(next);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Persistence: `<world>/data/create_tracks.dat` (`RailwaySavedData`)
// ---------------------------------------------------------------------------

fn tracks_dat_path(level_root: &Path) -> std::path::PathBuf {
    level_root.join("data").join("create_tracks.dat")
}

/// Loads `data/create_tracks.dat` (graphs, edge points, signal blocks, trains).
#[expect(clippy::too_many_lines)]
pub fn load_saved_data(level_root: &Path) {
    let path = tracks_dat_path(level_root);
    let Ok(raw) = std::fs::read(&path) else {
        return;
    };
    let mut decoder = GzDecoder::new(raw.as_slice());
    let mut uncompressed = Vec::new();
    if decoder
        .by_ref()
        .take(16 * 1024 * 1024)
        .read_to_end(&mut uncompressed)
        .is_err()
    {
        return;
    }
    let mut cursor = Cursor::new(uncompressed);
    let mut reader = NbtReadHelperJava::new(&mut cursor);
    let Ok(nbt) = Nbt::read(&mut reader) else {
        return;
    };
    let Some(data) = nbt.root_tag.get_compound("data") else {
        return;
    };
    let palette = data
        .get_list("DimensionPalette")
        .map_or_else(DimensionPalette::default, DimensionPalette::read_nbt);

    let mut mgr = railways()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mgr.graphs.clear();
    mgr.signal_groups.clear();

    if let Some(graphs_list) = data.get_list("RailGraphs") {
        for tag in graphs_list {
            let Some(gc) = tag.extract_compound() else {
                continue;
            };
            let net_id = mgr.next_graph_net_id;
            mgr.next_graph_net_id += 1;
            let mut g = TrackGraph::new(net_id);
            if let Some(id) = gc.get_uuid("Id") {
                g.id = id;
            }
            if let Some(col) = gc.get_int("Color") {
                g.color = col;
            }
            let mut idx_to_node = Vec::new();
            let nodes_list = gc.get_list("Nodes").unwrap_or(&[]);
            for ntag in nodes_list {
                if let Some(nc) = ntag.extract_compound()
                    && let Some(loc_c) = nc.get_compound("Location")
                    && let Some(loc) = TrackNodeLocation::read_nbt(loc_c, &palette)
                {
                    let normal = nc
                        .get_list("Normal")
                        .and_then(read_vec3_list)
                        .unwrap_or_else(|| Vector3::new(0.0, 1.0, 0.0));
                    let nid = g.get_or_add_node(loc, normal);
                    idx_to_node.push(Some(nid));
                } else {
                    idx_to_node.push(None);
                }
            }
            for (from_idx, ntag) in nodes_list.iter().enumerate() {
                let Some(Some(n1)) = idx_to_node.get(from_idx).copied() else {
                    continue;
                };
                let Some(nc) = ntag.extract_compound() else {
                    continue;
                };
                for ctag in nc.get_list("Connections").unwrap_or(&[]) {
                    let Some(cc) = ctag.extract_compound() else {
                        continue;
                    };
                    let to_idx = cc.get_int("To").unwrap_or(-1);
                    let Some(Some(n2)) = usize::try_from(to_idx)
                        .ok()
                        .and_then(|i| idx_to_node.get(i).copied())
                    else {
                        continue;
                    };
                    let ed = cc.get_compound("EdgeData");
                    let mat = ed
                        .and_then(|e| e.get_string("Material"))
                        .unwrap_or("create:andesite");
                    let turn =
                        ed.and_then(|e| BezierConnection::read_nbt(e, BlockPos::new(0, 0, 0)));
                    g.connect(n1, n2, mat, turn);
                }
            }
            if let Some(pts_comp) = gc.get_compound("Points") {
                for (ptype, plist_tag) in &pts_comp.child_tags {
                    let NbtTag::List(plist) = plist_tag else {
                        continue;
                    };
                    for ptag in plist {
                        if let Some(pc) = ptag.extract_compound()
                            && let Some(pt) = read_edge_point_nbt(ptype, pc, &palette)
                        {
                            g.add_point(pt);
                        }
                    }
                }
            }
            let gid = g.id;
            mgr.graphs.insert(gid, g);
        }
    }

    if let Some(sg_list) = data.get_list("SignalBlocks") {
        for tag in sg_list {
            if let Some(sc) = tag.extract_compound()
                && let Some(id) = sc.get_uuid("Id")
            {
                mgr.signal_groups.insert(
                    id,
                    SignalEdgeGroup {
                        id,
                        color: color_index_from_name(sc.get_string("Color").unwrap_or("YELLOW")),
                        fallback: sc.get_bool("Fallback").unwrap_or(false),
                        occupied_by: HashSet::new(),
                    },
                );
            }
        }
    }
    mgr.dirty = false;
    drop(mgr);

    if let Some(trains_list) = data.get_list("Trains") {
        super::train::load_trains_nbt(trains_list, &palette);
    }
}

/// Saves `data/create_tracks.dat` when railway state is present or dirty.
pub fn save_saved_data(level_root: &Path) {
    let mut palette = DimensionPalette::default();
    palette.register("minecraft:overworld");

    let (graphs_nbt, groups_nbt, has_any) = {
        let mut mgr = railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let has = !mgr.graphs.is_empty() || mgr.dirty;
        if !has {
            return;
        }
        let mut g_tags = Vec::with_capacity(mgr.graphs.len());
        for g in mgr.graphs.values() {
            for node in g.nodes.values() {
                palette.register(&node.loc.dim);
            }
            for pt in g.points.values() {
                palette.register(&pt.edge[0].dim);
                palette.register(&pt.edge[1].dim);
            }
            g_tags.push(NbtTag::Compound(write_graph_nbt(g, &palette)));
        }
        let mut sg_tags = Vec::with_capacity(mgr.signal_groups.len());
        for sg in mgr.signal_groups.values() {
            let mut c = NbtCompound::new();
            c.put_uuid("Id", sg.id);
            c.put_string("Color", color_name_from_index(sg.color).to_owned());
            c.put_bool("Fallback", sg.fallback);
            sg_tags.push(NbtTag::Compound(c));
        }
        mgr.dirty = false;
        (g_tags, sg_tags, has)
    };
    if !has_any {
        return;
    }

    let trains_nbt = super::train::write_trains_nbt(&mut palette);
    let mut data = NbtCompound::new();
    data.put("DimensionPalette", NbtTag::List(palette.write_nbt()));
    data.put("RailGraphs", NbtTag::List(graphs_nbt));
    data.put("SignalBlocks", NbtTag::List(groups_nbt));
    data.put("Trains", NbtTag::List(trains_nbt));

    let mut root = NbtCompound::new();
    root.put_int("DataVersion", DATA_VERSION_1_21_1);
    root.put_compound("data", data);

    let path = tracks_dat_path(level_root);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let raw = Nbt::new(String::new(), root).write();
    let mut gz = Vec::new();
    let mut enc = GzEncoder::new(&mut gz, Compression::default());
    if enc.write_all(&raw).is_ok() && enc.finish().is_ok() {
        let _ = std::fs::write(&path, &gz);
    }
}

fn write_graph_nbt(g: &TrackGraph, palette: &DimensionPalette) -> NbtCompound {
    let mut gc = NbtCompound::new();
    gc.put_uuid("Id", g.id);
    gc.put_int("Color", g.color);

    let mut ordered_nodes: Vec<&TrackNode> = g.nodes.values().collect();
    ordered_nodes.sort_by_key(|n| n.net_id);
    let id_to_idx: HashMap<i32, i32> = ordered_nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.net_id, i as i32))
        .collect();

    let mut nodes_list = Vec::with_capacity(ordered_nodes.len());
    for node in &ordered_nodes {
        let mut nc = NbtCompound::new();
        nc.put_compound("Location", node.loc.write_nbt(palette));
        nc.put("Normal", write_vec3_list(node.normal));
        let mut conns = Vec::new();
        for (&(a, b), edge) in &g.edges {
            if a != node.net_id {
                continue;
            }
            if let Some(&to_idx) = id_to_idx.get(&b) {
                let mut cc = NbtCompound::new();
                cc.put_int("To", to_idx);
                let mut ed = edge
                    .turn
                    .as_ref()
                    .map_or_else(NbtCompound::new, |t| t.write_nbt(BlockPos::new(0, 0, 0)));
                ed.put_string("Material", edge.material.clone());
                cc.put_compound("EdgeData", ed);
                conns.push(NbtTag::Compound(cc));
            }
        }
        if !conns.is_empty() {
            nc.put("Connections", NbtTag::List(conns));
        }
        nodes_list.push(NbtTag::Compound(nc));
    }
    gc.put("Nodes", NbtTag::List(nodes_list));

    let mut stations = Vec::new();
    let mut signals = Vec::new();
    let mut observers = Vec::new();
    for pt in g.points.values() {
        let tag = NbtTag::Compound(write_edge_point_nbt(pt, palette));
        match pt.data {
            EdgePointData::Station { .. } => stations.push(tag),
            EdgePointData::Signal { .. } => signals.push(tag),
            EdgePointData::Observer { .. } => observers.push(tag),
        }
    }
    let mut pts = NbtCompound::new();
    if !stations.is_empty() {
        pts.put(POINT_STATION, NbtTag::List(stations));
    }
    if !signals.is_empty() {
        pts.put(POINT_SIGNAL, NbtTag::List(signals));
    }
    if !observers.is_empty() {
        pts.put(POINT_OBSERVER, NbtTag::List(observers));
    }
    gc.put_compound("Points", pts);
    gc
}

fn write_edge_point_nbt(pt: &TrackEdgePoint, palette: &DimensionPalette) -> NbtCompound {
    let mut c = NbtCompound::new();
    c.put_uuid("Id", pt.id);
    c.put_double("Position", pt.position);
    c.put(
        "Edge",
        NbtTag::List(vec![
            NbtTag::Compound(pt.edge[0].write_nbt(palette)),
            NbtTag::Compound(pt.edge[1].write_nbt(palette)),
        ]),
    );
    match &pt.data {
        EdgePointData::Station {
            name,
            assembling,
            be_pos,
            be_dim,
            ..
        } => {
            inventory::write_block_pos(&mut c, "BlockEntityPos", *be_pos);
            c.put_string("BlockEntityDimension", be_dim.clone());
            c.put_string("Name", name.clone());
            c.put_bool("Assembling", *assembling);
        }
        EdgePointData::Signal {
            groups,
            types,
            states,
            ..
        } => {
            if let Some(g1) = groups[0] {
                c.put_uuid("Group1", g1);
            }
            if let Some(g2) = groups[1] {
                c.put_uuid("Group2", g2);
            }
            c.put_string("Type1", types[0].nbt_name().to_owned());
            c.put_string("Type2", types[1].nbt_name().to_owned());
            c.put_string("State1", states[0].nbt_name().to_owned());
            c.put_string("State2", states[1].nbt_name().to_owned());
        }
        EdgePointData::Observer {
            be_pos,
            be_dim,
            filter,
            activated,
            ..
        } => {
            inventory::write_block_pos(&mut c, "BlockEntityPos", *be_pos);
            c.put_string("BlockEntityDimension", be_dim.clone());
            c.put_int("Activated", *activated);
            let mut fnbt = NbtCompound::new();
            if !filter.is_empty() {
                filter.write_item_stack(&mut fnbt);
            }
            c.put_compound("Filter", fnbt);
        }
    }
    c
}

fn read_edge_point_nbt(
    ptype: &str,
    c: &NbtCompound,
    palette: &DimensionPalette,
) -> Option<TrackEdgePoint> {
    let id = c.get_uuid("Id")?;
    let position = c.get_double("Position").unwrap_or(0.0);
    let edge_list = c.get_list("Edge")?;
    if edge_list.len() < 2 {
        return None;
    }
    let e0 = TrackNodeLocation::read_nbt(edge_list[0].extract_compound()?, palette)?;
    let e1 = TrackNodeLocation::read_nbt(edge_list[1].extract_compound()?, palette)?;
    let data = match ptype {
        POINT_STATION => EdgePointData::Station {
            name: c.get_string("Name").unwrap_or("Track Station").to_owned(),
            assembling: c.get_bool("Assembling").unwrap_or(false),
            be_pos: inventory::read_block_pos(c, "BlockEntityPos")
                .unwrap_or_else(|| BlockPos::new(0, 0, 0)),
            be_dim: c
                .get_string("BlockEntityDimension")
                .unwrap_or("minecraft:overworld")
                .to_owned(),
            ports: HashMap::new(),
        },
        POINT_SIGNAL => EdgePointData::Signal {
            groups: [c.get_uuid("Group1"), c.get_uuid("Group2")],
            types: [
                if c.get_string("Type1") == Some("CROSS_SIGNAL") {
                    SignalType::Cross
                } else {
                    SignalType::Entry
                },
                if c.get_string("Type2") == Some("CROSS_SIGNAL") {
                    SignalType::Cross
                } else {
                    SignalType::Entry
                },
            ],
            states: [
                SignalState::from_nbt(c.get_string("State1").unwrap_or("GREEN")),
                SignalState::from_nbt(c.get_string("State2").unwrap_or("GREEN")),
            ],
            forced_red: [false, false],
        },
        POINT_OBSERVER => EdgePointData::Observer {
            be_pos: inventory::read_block_pos(c, "BlockEntityPos")
                .unwrap_or_else(|| BlockPos::new(0, 0, 0)),
            be_dim: c
                .get_string("BlockEntityDimension")
                .unwrap_or("minecraft:overworld")
                .to_owned(),
            filter: c
                .get_compound("Filter")
                .and_then(ItemStack::read_item_stack)
                .unwrap_or_else(|| ItemStack::EMPTY.clone()),
            activated: c.get_int("Activated").unwrap_or(0),
            current_train: None,
        },
        _ => return None,
    };
    Some(TrackEdgePoint {
        id,
        edge: [e0, e1],
        position,
        data,
    })
}

const fn color_name_from_index(idx: u8) -> &'static str {
    match idx {
        1 => "GREEN",
        2 => "BLUE",
        3 => "ORANGE",
        4 => "LAVENDER",
        5 => "RED",
        6 => "CYAN",
        7 => "BROWN",
        8 => "WHITE",
        _ => "YELLOW",
    }
}

fn color_index_from_name(name: &str) -> u8 {
    match name {
        "GREEN" => 1,
        "BLUE" => 2,
        "ORANGE" => 3,
        "LAVENDER" => 4,
        "RED" => 5,
        "CYAN" => 6,
        "BROWN" => 7,
        "WHITE" => 8,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_graph_sync_packet_uses_fixed_i32_net_id_and_dimension_palette() {
        let mut g = TrackGraph::new(7);
        let a =
            TrackNodeLocation::from_world_pos(Vector3::new(0.5, 64.0, 0.5), "minecraft:overworld");
        let b =
            TrackNodeLocation::from_world_pos(Vector3::new(5.5, 64.0, 0.5), "minecraft:overworld");
        let n1 = g.get_or_add_node(a, Vector3::new(0.0, 1.0, 0.0));
        let n2 = g.get_or_add_node(b, Vector3::new(0.0, 1.0, 0.0));
        g.connect(n1, n2, "create:andesite", None);

        let bytes = encode_graph_sync_full(&g, true);
        // Header: 16B UUID + 4B BE i32 netId(7) + bool(false) + bool(true) + 4B BE i32 dims(1)
        assert_eq!(&bytes[16..20], &7i32.to_be_bytes());
        assert_eq!(bytes[20], 0);
        assert_eq!(bytes[21], 1);
        assert_eq!(&bytes[22..26], &1i32.to_be_bytes());
    }
}
