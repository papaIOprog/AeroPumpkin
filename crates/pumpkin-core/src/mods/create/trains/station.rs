//! Create's track station, track signal, track observer, small/large bogeys,
//! and train controls blocks.
//!
//! Ported from `com.simibubi.create.content.trains.{station,signal,observer,bogey}`
//! and `content.contraptions.actors.trainControls` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::graph::{
    self, EdgePointData, GlobalPackagePort, SignalState, SignalType, TrackEdgePoint, read_uuid_wire,
};
use super::track;
use super::train;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetComparatorOutputArgs,
    GetRedstonePowerArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnShortInteractArgs,
    OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, direction_name, flag, set_props};
use crate::mods::create::logistics::filter::{self, FilteringBehaviour};
use crate::mods::create::logistics::inventory::{self, SlotBuffer};
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::world::World;

/// Block / BE IDs.
pub const TRACK_STATION: &str = "create:track_station";
pub const TRACK_SIGNAL: &str = "create:track_signal";
pub const TRACK_OBSERVER: &str = "create:track_observer";
pub const SMALL_BOGEY: &str = "create:small_bogey";
pub const LARGE_BOGEY: &str = "create:large_bogey";
pub const BOGEY_BE: &str = "create:bogey";
pub const CONTROLS: &str = "create:controls";

/// C2S / S2C station & train configuration packets.
pub const CONFIGURE_STATION: &str = "create:configure_station";
pub const C_CONFIGURE_TRAIN: &str = "create:c_configure_train";
pub const S_CONFIGURE_TRAIN: &str = "create:s_configure_train";

const DOOR_CONTROLS: [&str; 6] = ["ALL", "NORTH", "EAST", "SOUTH", "WEST", "NONE"];

// ---------------------------------------------------------------------------
// Shared `TrackTargetingBehaviour` state (Station, Signal, Observer)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TrackTargetingData {
    pub id: Uuid,
    /// Relative offset `track_pos - be_pos`.
    pub target_track: BlockPos,
    pub ortho: bool,
    pub target_direction: bool,
    pub bezier: Option<(BlockPos, i32)>,
    pub registered: bool,
}

impl Default for TrackTargetingData {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            target_track: BlockPos::new(0, 0, 0),
            ortho: false,
            target_direction: true,
            bezier: None,
            registered: false,
        }
    }
}

impl TrackTargetingData {
    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_uuid("Id", self.id);
        inventory::write_block_pos(nbt, "TargetTrack", self.target_track);
        nbt.put_bool("Ortho", self.ortho);
        nbt.put_bool("TargetDirection", self.target_direction);
        if let Some((key, seg)) = self.bezier {
            let mut b = NbtCompound::new();
            b.put_int("Segment", seg);
            inventory::write_block_pos(&mut b, "Key", key);
            nbt.put_compound("Bezier", b);
        }
    }

    #[must_use]
    pub fn read_nbt(nbt: &NbtCompound) -> Self {
        let mut d = Self::default();
        if let Some(id) = nbt.get_uuid("Id") {
            d.id = id;
        }
        if let Some(p) = inventory::read_block_pos(nbt, "TargetTrack") {
            d.target_track = p;
        }
        d.ortho = nbt.get_bool("Ortho").unwrap_or(false);
        d.target_direction = nbt.get_bool("TargetDirection").unwrap_or(true);
        if let Some(b) = nbt.get_compound("Bezier")
            && let Some(key) = inventory::read_block_pos(b, "Key")
        {
            d.bezier = Some((key, b.get_int("Segment").unwrap_or(0)));
        }
        d
    }

    #[must_use]
    pub fn world_track_pos(&self, be_pos: BlockPos) -> BlockPos {
        BlockPos(be_pos.0 + self.target_track.0)
    }
}

/// Whether `stack` is one of the 3 track-targeting blocks.
#[must_use]
pub fn is_track_targeting_item(stack: &ItemStack) -> bool {
    matches!(
        stack.item.registry_key,
        TRACK_STATION | TRACK_SIGNAL | TRACK_OBSERVER
    )
}

/// `TrackTargetingBlockItem`: click 1 on a track stores target components,
/// click 2 places the station/signal/observer linked to that track.
pub struct TrackTargetingItem;

impl ItemMetadata for TrackTargetingItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[TRACK_STATION, TRACK_SIGNAL, TRACK_OBSERVER])
    }
}

impl ItemBehaviour for TrackTargetingItem {
    #[expect(clippy::too_many_lines)]
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        let Some(pos_comp) = mods::data_component_type_id(super::TARGET_SELECTED_POS) else {
            return BlockActionResult::Pass;
        };
        let dir_comp = mods::data_component_type_id(super::TARGET_SELECTED_DIR);
        let bez_comp = mods::data_component_type_id(super::TARGET_BEZIER);

        if player.get_entity().is_sneaking() {
            if item.get_modded_component(pos_comp).is_some() {
                item.remove_modded_component(pos_comp);
                if let Some(dc) = dir_comp {
                    item.remove_modded_component(dc);
                }
                if let Some(bc) = bez_comp {
                    item.remove_modded_component(bc);
                }
                return BlockActionResult::Success;
            }
            return BlockActionResult::Pass;
        }

        let world = player.world();
        // Click 1 on track: select track position + direction.
        if block.name == track::TRACK && item.get_modded_component(pos_comp).is_none() {
            let facing = player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction();
            let positive = matches!(facing, BlockDirection::East | BlockDirection::South);
            item.set_modded_component(
                pos_comp,
                NbtTag::IntArray(vec![location.0.x, location.0.y, location.0.z]),
            );
            if let Some(dc) = dir_comp {
                item.set_modded_component(dc, NbtTag::Byte(i8::from(positive)));
            }
            return BlockActionResult::Success;
        }

        // Click 2 anywhere else: place the station/signal/observer linked to the selected track.
        if let Some(sel_tag) = item.get_modded_component(pos_comp).cloned() {
            let mut tmp = NbtCompound::new();
            tmp.put("p", sel_tag);
            let Some(track_pos) = inventory::read_block_pos(&tmp, "p") else {
                return BlockActionResult::Pass;
            };
            let place_pos = location.offset(face.to_offset());
            if !world.get_block_state(&place_pos).replaceable() {
                return BlockActionResult::Consume;
            }
            let dist_sq = place_pos
                .to_centered_f64()
                .squared_distance_to_vec(&track_pos.to_centered_f64());
            if dist_sq > 16.0 * 16.0 {
                return BlockActionResult::Consume;
            }
            let Some(target_block) = Block::from_registry_key(item.item.registry_key) else {
                return BlockActionResult::Pass;
            };
            let target_dir = dir_comp
                .and_then(|dc| item.get_modded_component(dc))
                .is_none_or(|t| !matches!(t, NbtTag::Byte(0)));
            let bezier = bez_comp
                .and_then(|bc| item.get_modded_component(bc))
                .and_then(|t| t.extract_compound())
                .and_then(|c| {
                    let key = inventory::read_block_pos(c, "curve_target")?;
                    Some((
                        BlockPos(key.0 - place_pos.0),
                        c.get_int("segment").unwrap_or(0),
                    ))
                });
            let rel = BlockPos(track_pos.0 - place_pos.0);
            world.set_block_state(
                &place_pos,
                target_block.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
            match target_block.name {
                TRACK_STATION => {
                    if let Some(be) = station_at(&world, &place_pos) {
                        be.set_target(&world, rel, target_dir, bezier);
                    }
                }
                TRACK_SIGNAL => {
                    if let Some(be) = signal_at(&world, &place_pos) {
                        be.set_target(&world, rel, target_dir, bezier);
                    }
                }
                TRACK_OBSERVER => {
                    if let Some(be) = track_observer_at(&world, &place_pos) {
                        be.set_target(&world, rel, target_dir, bezier);
                    }
                }
                _ => {}
            }
            item.remove_modded_component(pos_comp);
            if let Some(dc) = dir_comp {
                item.remove_modded_component(dc);
            }
            if let Some(bc) = bez_comp {
                item.remove_modded_component(bc);
            }
            if player.gamemode.load() != GameMode::Creative {
                item.decrement(1);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// 1. Station (`create:track_station`)
// ---------------------------------------------------------------------------

struct StationState {
    targeting: TrackTargetingData,
    name: String,
    door_control: String,
    output_buffer: SlotBuffer,
    last_exception: Option<String>,
    failed_carriage_index: i32,
    prev_train_name: Option<String>,
    prev_train_color: i32,
    imminent_train: Option<Uuid>,
    train_present: bool,
    train_can_disassemble: bool,
    train_backwards: bool,
    train_has_schedule: bool,
}

impl Default for StationState {
    fn default() -> Self {
        Self {
            targeting: TrackTargetingData::default(),
            name: "Track Station".to_owned(),
            door_control: "ALL".to_owned(),
            output_buffer: SlotBuffer::new(8),
            last_exception: None,
            failed_carriage_index: -1,
            prev_train_name: None,
            prev_train_color: 0,
            imminent_train: None,
            train_present: false,
            train_can_disassemble: false,
            train_backwards: false,
            train_has_schedule: false,
        }
    }
}

/// Create's `StationBlockEntity` (`create:track_station`).
pub struct StationBlockEntity {
    position: BlockPos,
    state: Mutex<StationState>,
}

impl StationBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(StationState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting = TrackTargetingData::read_nbt(nbt);
        if let Some(dc) = nbt.get_string("DoorControl") {
            dc.clone_into(&mut s.door_control);
        }
        if let Some(out) = nbt.get_compound("OutputBuffer")
            && let Some(stacks) = inventory::read_stacks(out)
        {
            for (slot, stack) in stacks.into_iter().take(8).enumerate() {
                s.output_buffer.set_stack(slot, stack);
            }
        }
        s.failed_carriage_index = nbt.get_int("FailedCarriageIndex").unwrap_or(-1);
        s.prev_train_name = nbt.get_string("PrevTrainName").map(str::to_owned);
        s.prev_train_color = nbt.get_int("PrevTrainColor").unwrap_or(0);
        drop(s);
        be
    }

    pub fn set_target(
        &self,
        world: &Arc<World>,
        rel: BlockPos,
        dir: bool,
        bezier: Option<(BlockPos, i32)>,
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting.target_track = rel;
        s.targeting.target_direction = dir;
        s.targeting.bezier = bezier;
        s.targeting.registered = false;
        drop(s);
        self.ensure_registered(world);
    }

    #[must_use]
    pub fn station_id(&self) -> Uuid {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .targeting
            .id
    }

    #[must_use]
    pub fn target_track_pos(&self) -> BlockPos {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .targeting
            .world_track_pos(self.position)
    }

    #[must_use]
    pub fn is_train_present(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .train_present
    }

    /// Registers this station's `GlobalStation` edge point in `RAILWAYS` and syncs to clients.
    fn ensure_registered(&self, world: &Arc<World>) {
        let (target_track, already, pid, name) = {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                s.targeting.world_track_pos(self.position),
                s.targeting.registered,
                s.targeting.id,
                s.name.clone(),
            )
        };
        if already || target_track == self.position {
            return;
        }
        let track_state = world.get_block_state_id(&target_track);
        if Block::from_state_id(track_state).name != track::TRACK {
            return;
        }
        let ortho = track::is_orthogonal_shape(track_state);
        // Ensure the track itself is in a graph.
        graph::propagate_rail_added(world, target_track);

        let assembling = flag(world.get_block_state_id(&self.position), "assembling");
        let synced = {
            let mut mgr = graph::railways()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((gid, e0, e1)) = mgr.find_edge_at(world, target_track) else {
                return;
            };
            let pt = TrackEdgePoint {
                id: pid,
                edge: [e0, e1],
                position: 0.5,
                data: EdgePointData::Station {
                    name,
                    assembling,
                    be_pos: self.position,
                    be_dim: world.dimension.minecraft_name.to_owned(),
                    ports: HashMap::new(),
                },
            };
            let snap = mgr.graphs.get_mut(&gid).map(|g| {
                g.add_point(pt);
                g.clone()
            });
            if snap.is_some() {
                mgr.dirty = true;
            }
            snap
        };
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting.ortho = ortho;
        s.targeting.registered = true;
        drop(s);
        if let Some(g) = synced {
            graph::broadcast_graph_sync(world, &g, true);
        }
        self.sync(world);
    }

    /// Configures station from `StationEditPacket` (`create:configure_station`).
    #[expect(clippy::too_many_lines)]
    pub fn apply_edit(
        &self,
        world: &Arc<World>,
        player: &Player,
        assembly_mode: bool,
        try_assemble: Option<bool>,
        door_control: Option<i32>,
        name: Option<&str>,
    ) {
        self.ensure_registered(world);
        let pid = self.station_id();
        {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(dc) = door_control
                && let Some(&dc_str) = DOOR_CONTROLS.get(dc.max(0) as usize)
            {
                dc_str.clone_into(&mut s.door_control);
            }
            if let Some(new_name) = name {
                let trimmed = new_name.trim();
                if !trimmed.is_empty() {
                    trimmed.clone_into(&mut s.name);
                }
            }
        }

        // Update assembly mode blockstate & GlobalStation metadata.
        let (block, st) = world.get_block_and_state(&self.position);
        let want_assembling = match try_assemble {
            Some(true) => {
                // Attempt train assembly!
                match train::assemble_from_station(world, self, player.gameprofile.id) {
                    Ok(train_id) => {
                        let mut s = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        s.last_exception = None;
                        s.failed_carriage_index = -1;
                        s.imminent_train = Some(train_id);
                        s.train_present = true;
                        s.train_can_disassemble = true;
                        false
                    }
                    Err(msg) => {
                        let mut s = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        s.last_exception = Some(msg);
                        true
                    }
                }
            }
            Some(false) => {
                // Disassemble present train if any.
                let tid = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .imminent_train;
                if let Some(tid) = tid {
                    train::disassemble_train(world, tid);
                }
                let mut s = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.imminent_train = None;
                s.train_present = false;
                s.train_can_disassemble = false;
                assembly_mode
            }
            None => assembly_mode,
        };

        if block.name == TRACK_STATION && flag(st.id, "assembling") != want_assembling {
            let next = set_props(block, st.id, &[("assembling", bool_str(want_assembling))]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }

        // Push updated station name & assembling state into GlobalStation and broadcast!
        let new_name = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .name
            .clone();
        let synced = {
            let mut mgr = graph::railways()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut updated_graph = None;
            for g in mgr.graphs.values_mut() {
                if let Some(pt) = g.points.get_mut(&pid)
                    && let EdgePointData::Station {
                        name: ref mut sname,
                        assembling: ref mut sasm,
                        ..
                    } = pt.data
                {
                    sname.clone_from(&new_name);
                    *sasm = want_assembling;
                    updated_graph = Some(g.clone());
                    break;
                }
            }
            if updated_graph.is_some() {
                mgr.dirty = true;
            }
            updated_graph
        };
        if let Some(g) = synced {
            graph::broadcast_graph_sync(world, &g, true);
        }
        self.sync(world);
    }

    /// Attaches a postbox at `postbox_pos` to this station's `GlobalStation`.
    pub fn attach_postbox(&self, postbox_pos: BlockPos, address: &str) {
        let pid = self.station_id();
        let mut mgr = graph::railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for g in mgr.graphs.values_mut() {
            if let Some(pt) = g.points.get_mut(&pid)
                && let EdgePointData::Station { ports, .. } = &mut pt.data
            {
                ports.insert(
                    postbox_pos,
                    GlobalPackagePort {
                        address: address.to_owned(),
                        pos: postbox_pos,
                        primed: false,
                    },
                );
                mgr.dirty = true;
                break;
            }
        }
    }

    /// Runs mail transfer with postboxes attached to this station while a train is present.
    pub fn run_mail_transfer(&self, world: &Arc<World>) {
        let pid = self.station_id();
        let port_positions: Vec<BlockPos> = {
            let mgr = graph::railways()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.graphs
                .values()
                .find_map(|g| match &g.points.get(&pid)?.data {
                    EdgePointData::Station { ports, .. } => Some(ports.keys().copied().collect()),
                    _ => None,
                })
                .unwrap_or_default()
        };
        for ppos in port_positions {
            let _ = crate::mods::create::logistics::postbox::postbox_at(world, &ppos);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for StationBlockEntity {
    fn resource_location(&self) -> &'static str {
        TRACK_STATION
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.ensure_registered(world);
        // Mirror live train presence at this station.
        let pid = self.station_id();
        let present = train::train_at_station(pid);
        let changed = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now_present = present.is_some();
            if s.imminent_train != present || s.train_present != now_present {
                s.imminent_train = present;
                s.train_present = now_present;
                s.train_can_disassemble = now_present;
                true
            } else {
                false
            }
        };
        if changed {
            world.update_neighbors(&self.position, None);
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting.write_nbt(nbt);
        nbt.put_string("DoorControl", s.door_control.clone());
        let mut out = NbtCompound::new();
        s.output_buffer.write(&mut out);
        nbt.put_compound("OutputBuffer", out);
        nbt.put_int("FailedCarriageIndex", s.failed_carriage_index);
        if let Some(ref name) = s.prev_train_name {
            nbt.put_string("PrevTrainName", name.clone());
        }
        nbt.put_int("PrevTrainColor", s.prev_train_color);
        if let Some(ref err) = s.last_exception {
            let mut ex = NbtCompound::new();
            ex.put_string("Component", format!("{{\"text\":\"{err}\"}}"));
            nbt.put_compound("LastException", ex);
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
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tid) = s.imminent_train {
            nbt.put_uuid("ImminentTrain", tid);
            if s.train_present {
                nbt.put_bool("TrainPresent", true);
            }
            if s.train_can_disassemble {
                nbt.put_bool("TrainCanDisassemble", true);
            }
            if s.train_backwards {
                nbt.put_bool("TrainBackwards", true);
            }
            if s.train_has_schedule {
                nbt.put_bool("TrainHasSchedule", true);
            }
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn station_at(world: &World, pos: &BlockPos) -> Option<Arc<StationBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Checks whether clicking `track_pos` with `held` should place or cycle a bogey
/// for any assembling station nearby (`StationBlock.trackClicked`).
pub fn try_track_assembly_click(
    world: &Arc<World>,
    track_pos: BlockPos,
    player: &Player,
    held: &mut ItemStack,
) -> bool {
    if !is_item(held, "create:railway_casing") {
        return false;
    }
    let state = world.get_block_state_id(&track_pos);
    let shape = mods::state_prop(state, "shape").unwrap_or("none");
    let axis = match shape {
        "xo" => "x",
        "zo" => "z",
        _ => return false,
    };
    let bogey_pos = track_pos.up();
    let cur = world.get_block(&bogey_pos);
    if cur.name == SMALL_BOGEY || cur.name == LARGE_BOGEY {
        let next_name = if cur.name == SMALL_BOGEY {
            LARGE_BOGEY
        } else {
            SMALL_BOGEY
        };
        if let Some(nb) = Block::from_registry_key(next_name) {
            let next = set_props(
                nb,
                nb.default_state.id,
                &[("axis", axis), ("waterlogged", "false")],
            );
            world.set_block_state(&bogey_pos, next, BlockFlags::NOTIFY_ALL);
            return true;
        }
        return false;
    }
    if !world.get_block_state(&bogey_pos).replaceable() {
        return false;
    }
    if let Some(sb) = Block::from_registry_key(SMALL_BOGEY) {
        let next = set_props(
            sb,
            sb.default_state.id,
            &[("axis", axis), ("waterlogged", "false")],
        );
        world.set_block_state(&bogey_pos, next, BlockFlags::NOTIFY_ALL);
        if player.gamemode.load() != GameMode::Creative {
            held.decrement(1);
        }
        return true;
    }
    false
}

/// C2S `create:configure_station` (`StationEditPacket`).
pub fn handle_configure_station(player: &Player, mut data: &[u8]) {
    if matches!(
        player.gamemode.load(),
        GameMode::Spectator | GameMode::Adventure
    ) {
        return;
    }
    let Ok(pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(_drop_schedule) = data.get_bool() else {
        return;
    };
    let Ok(assembly_mode) = data.get_bool() else {
        return;
    };
    let try_assemble = if data.get_bool().unwrap_or(false) {
        data.get_bool().ok()
    } else {
        None
    };
    let door_control = if data.get_bool().unwrap_or(false) {
        data.get_var_int().ok().map(|v| v.0)
    } else {
        None
    };
    let name = if data.get_bool().unwrap_or(false) {
        data.get_str_bounded(256).ok().map(String::from)
    } else {
        None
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
    if let Some(be) = station_at(&world, &pos) {
        be.apply_edit(
            &world,
            player,
            assembly_mode,
            try_assemble,
            door_control,
            name.as_deref(),
        );
    }
}

/// C2S `create:c_configure_train` (`TrainEditPacket.Serverbound`).
pub fn handle_configure_train(player: &Player, mut data: &[u8]) {
    let Some(id) = read_uuid_wire(&mut data) else {
        return;
    };
    let Ok(name) = data.get_str_bounded(256).map(String::from) else {
        return;
    };
    let Ok(icon) = data.get_str_bounded(256).map(String::from) else {
        return;
    };
    let Ok(map_color) = data.get_i32_be() else {
        return;
    };
    train::update_train_metadata(&player.world(), id, &name, &icon, map_color);
}

/// Create's `StationBlock` (`create:track_station`).
pub struct StationBlock;

impl BlockMetadata for StationBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[TRACK_STATION])
    }
}

impl BlockBehaviour for StationBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("assembling", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(StationBlockEntity::new(*args.position)));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = station_at(args.world, args.position)
        {
            remove_edge_point_from_graphs(args.world, be.station_id());
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(
            if station_at(args.world, args.position).is_some_and(|s| s.is_train_present()) {
                15
            } else {
                0
            },
        )
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

fn remove_edge_point_from_graphs(world: &Arc<World>, id: Uuid) {
    let synced = {
        let mut mgr = graph::railways()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = None;
        for g in mgr.graphs.values_mut() {
            if g.remove_point(id).is_some() {
                out = Some(g.clone());
                break;
            }
        }
        if out.is_some() {
            mgr.dirty = true;
        }
        out
    };
    if let Some(g) = synced {
        graph::broadcast_graph_sync(world, &g, true);
    }
}

// ---------------------------------------------------------------------------
// 2. Track Signal (`create:track_signal`)
// ---------------------------------------------------------------------------

struct SignalBeState {
    targeting: TrackTargetingData,
    signal_type: SignalType,
    signal_state: SignalState,
    overlay: &'static str,
    power: bool,
}

impl Default for SignalBeState {
    fn default() -> Self {
        Self {
            targeting: TrackTargetingData::default(),
            signal_type: SignalType::Entry,
            signal_state: SignalState::Green,
            overlay: "RENDER",
            power: false,
        }
    }
}

/// Create's `SignalBlockEntity` (`create:track_signal`).
pub struct SignalBlockEntity {
    position: BlockPos,
    state: Mutex<SignalBeState>,
}

impl SignalBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(SignalBeState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting = TrackTargetingData::read_nbt(nbt);
        s.signal_state = SignalState::from_nbt(nbt.get_string("State").unwrap_or("GREEN"));
        s.overlay = match nbt.get_string("Overlay") {
            Some("SKIP") => "SKIP",
            Some("DUAL") => "DUAL",
            _ => "RENDER",
        };
        s.power = nbt.get_bool("Power").unwrap_or(false);
        drop(s);
        be
    }

    pub fn set_target(
        &self,
        world: &Arc<World>,
        rel: BlockPos,
        dir: bool,
        bezier: Option<(BlockPos, i32)>,
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting.target_track = rel;
        s.targeting.target_direction = dir;
        s.targeting.bezier = bezier;
        s.targeting.registered = false;
        drop(s);
        self.ensure_registered(world);
    }

    #[must_use]
    pub fn signal_id(&self) -> Uuid {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .targeting
            .id
    }

    #[must_use]
    pub fn is_red(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .signal_state
            == SignalState::Red
    }

    pub fn cycle_type(&self, world: &Arc<World>) {
        let next_type = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.signal_type = match s.signal_type {
                SignalType::Entry => SignalType::Cross,
                SignalType::Cross => SignalType::Entry,
            };
            s.signal_type
        };
        let (block, st) = world.get_block_and_state(&self.position);
        if block.name == TRACK_SIGNAL {
            let next = set_props(block, st.id, &[("type", next_type.prop_name())]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }
        self.sync(world);
    }

    fn ensure_registered(&self, world: &Arc<World>) {
        let (target_track, already, pid, stype) = {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                s.targeting.world_track_pos(self.position),
                s.targeting.registered,
                s.targeting.id,
                s.signal_type,
            )
        };
        if already || target_track == self.position {
            return;
        }
        if world.get_block(&target_track).name != track::TRACK {
            return;
        }
        graph::propagate_rail_added(world, target_track);
        let synced = {
            let mut mgr = graph::railways()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((gid, e0, e1)) = mgr.find_edge_at(world, target_track) else {
                return;
            };
            let pt = TrackEdgePoint {
                id: pid,
                edge: [e0, e1],
                position: 0.5,
                data: EdgePointData::Signal {
                    groups: [Some(gid), Some(gid)],
                    types: [stype, stype],
                    states: [SignalState::Green, SignalState::Green],
                    forced_red: [false, false],
                },
            };
            let snap = mgr.graphs.get_mut(&gid).map(|g| {
                g.add_point(pt);
                g.clone()
            });
            if snap.is_some() {
                mgr.dirty = true;
            }
            snap
        };
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .targeting
            .registered = true;
        if let Some(g) = synced {
            graph::broadcast_graph_sync(world, &g, true);
        }
        self.sync(world);
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for SignalBlockEntity {
    fn resource_location(&self) -> &'static str {
        TRACK_SIGNAL
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.ensure_registered(world);
        let powered = flag(world.get_block_state_id(&self.position), "powered");
        let changed = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next_state = if powered {
                SignalState::Red
            } else {
                SignalState::Green
            };
            if s.power != powered || s.signal_state != next_state {
                s.power = powered;
                s.signal_state = next_state;
                true
            } else {
                false
            }
        };
        if changed {
            world.update_neighbors(&self.position, None);
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.targeting.write_nbt(nbt);
        nbt.put_string("State", s.signal_state.nbt_name().to_owned());
        nbt.put_string("Overlay", s.overlay.to_owned());
        nbt.put_bool("Power", s.power);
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
pub fn signal_at(world: &World, pos: &BlockPos) -> Option<Arc<SignalBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `SignalBlock` (`create:track_signal`).
pub struct SignalBlock;

impl BlockMetadata for SignalBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[TRACK_SIGNAL])
    }
}

impl BlockBehaviour for SignalBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SignalBlockEntity::new(*args.position)));
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = block_receives_redstone_power(args.world, args.position);
        if flag(state, "powered") != powered {
            let next = set_props(args.block, state, &[("powered", bool_str(powered))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = signal_at(args.world, args.position)
        {
            remove_edge_point_from_graphs(args.world, be.signal_id());
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(
            if signal_at(args.world, args.position).is_some_and(|s| s.is_red()) {
                15
            } else {
                0
            },
        )
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            if let Some(be) = signal_at(args.world, args.position) {
                be.cycle_type(args.world);
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// 3. Track Observer (`create:track_observer`)
// ---------------------------------------------------------------------------

/// Create's `TrackObserverBlockEntity` (`create:track_observer`).
pub struct TrackObserverBlockEntity {
    position: BlockPos,
    targeting: Mutex<TrackTargetingData>,
    filtering: FilteringBehaviour,
}

impl TrackObserverBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            targeting: Mutex::new(TrackTargetingData::default()),
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.targeting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = TrackTargetingData::read_nbt(nbt);
        be.filtering.read_nbt(nbt);
        be
    }

    pub fn set_target(
        &self,
        world: &Arc<World>,
        rel: BlockPos,
        dir: bool,
        bezier: Option<(BlockPos, i32)>,
    ) {
        let mut t = self
            .targeting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        t.target_track = rel;
        t.target_direction = dir;
        t.bezier = bezier;
        t.registered = false;
        drop(t);
        self.ensure_registered(world);
    }

    #[must_use]
    pub fn observer_id(&self) -> Uuid {
        self.targeting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .id
    }

    fn ensure_registered(&self, world: &Arc<World>) {
        let (target_track, already, pid) = {
            let t = self
                .targeting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (t.world_track_pos(self.position), t.registered, t.id)
        };
        if already || target_track == self.position {
            return;
        }
        if world.get_block(&target_track).name != track::TRACK {
            return;
        }
        graph::propagate_rail_added(world, target_track);
        let synced = {
            let mut mgr = graph::railways()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((gid, e0, e1)) = mgr.find_edge_at(world, target_track) else {
                return;
            };
            let pt = TrackEdgePoint {
                id: pid,
                edge: [e0, e1],
                position: 0.5,
                data: EdgePointData::Observer {
                    be_pos: self.position,
                    be_dim: world.dimension.minecraft_name.to_owned(),
                    filter: self.filtering.filter(),
                    activated: 0,
                    current_train: None,
                },
            };
            let snap = mgr.graphs.get_mut(&gid).map(|g| {
                g.add_point(pt);
                g.clone()
            });
            if snap.is_some() {
                mgr.dirty = true;
            }
            snap
        };
        self.targeting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .registered = true;
        if let Some(g) = synced {
            graph::broadcast_graph_sync(world, &g, true);
        }
        self.sync(world);
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for TrackObserverBlockEntity {
    fn resource_location(&self) -> &'static str {
        TRACK_OBSERVER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.ensure_registered(world);
        let target_track = self
            .targeting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_track_pos(self.position);
        let active = train::any_train_near(world, target_track);
        let (block, state) = world.get_block_and_state(&self.position);
        if block.name == TRACK_OBSERVER && flag(state.id, "powered") != active {
            let next = set_props(block, state.id, &[("powered", bool_str(active))]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            world.update_neighbors(&self.position, None);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.targeting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_nbt(nbt);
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
pub fn track_observer_at(world: &World, pos: &BlockPos) -> Option<Arc<TrackObserverBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `TrackObserverBlock` (`create:track_observer`).
pub struct TrackObserverBlock;

impl BlockMetadata for TrackObserverBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[TRACK_OBSERVER])
    }
}

impl BlockBehaviour for TrackObserverBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(TrackObserverBlockEntity::new(*args.position)));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = track_observer_at(args.world, args.position)
        {
            remove_edge_point_from_graphs(args.world, be.observer_id());
            let f = be.filtering.filter();
            if filter::is_filter_item(&f) {
                args.world
                    .drop_stack_at(args.position.to_centered_f64(), Vector3::default(), f);
            }
        }
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if flag(args.state.id, "powered") {
            15
        } else {
            0
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(be) = track_observer_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if be
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            be.sync(args.world);
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Bogeys (`create:small_bogey`, `create:large_bogey`, BE `create:bogey`)
// ---------------------------------------------------------------------------

/// Create's `StandardBogeyBlockEntity` (`create:bogey`).
pub struct StandardBogeyBlockEntity {
    position: BlockPos,
    bogey_data: Mutex<NbtCompound>,
}

impl StandardBogeyBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        let mut data = NbtCompound::new();
        data.put_string("BogeyStyle", "create:standard".to_owned());
        data.put_bool("UpsideDown", false);
        Self {
            position,
            bogey_data: Mutex::new(data),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        if let Some(bd) = nbt.get_compound("BogeyData") {
            *be.bogey_data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = bd.clone();
        }
        be
    }

    #[must_use]
    pub fn bogey_data(&self) -> NbtCompound {
        self.bogey_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl BlockEntity for StandardBogeyBlockEntity {
    fn resource_location(&self) -> &'static str {
        BOGEY_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_compound("BogeyData", self.bogey_data());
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

/// Create's `StandardBogeyBlock` (`create:small_bogey` & `create:large_bogey`).
pub struct StandardBogeyBlock<const LARGE: bool>;

impl<const LARGE: bool> BlockMetadata for StandardBogeyBlock<LARGE> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[if LARGE { LARGE_BOGEY } else { SMALL_BOGEY }])
    }
}

impl<const LARGE: bool> BlockBehaviour for StandardBogeyBlock<LARGE> {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = match args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
        {
            BlockDirection::East | BlockDirection::West => "x",
            _ => "z",
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("axis", axis),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(StandardBogeyBlockEntity::new(*args.position)));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let other = if LARGE { SMALL_BOGEY } else { LARGE_BOGEY };
            if let Some(ob) = Block::from_registry_key(other) {
                let st = args.world.get_block_state_id(args.position);
                let next = set_props(
                    ob,
                    ob.default_state.id,
                    &[
                        ("axis", mods::state_prop(st, "axis").unwrap_or("z")),
                        (
                            "waterlogged",
                            mods::state_prop(st, "waterlogged").unwrap_or("false"),
                        ),
                    ],
                );
                let be = args.world.get_block_entity(args.position);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                if let Some(be) = be {
                    args.world.add_block_entity(be);
                }
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// 5. Train Controls (`create:controls`, no BlockEntity)
// ---------------------------------------------------------------------------

/// Create's `ControlsBlock` (`create:controls`).
pub struct ControlsBlock;

impl BlockMetadata for ControlsBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CONTROLS])
    }
}

impl BlockBehaviour for ControlsBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let dir = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            dir
        } else {
            dir.opposite()
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("open", "false"),
                ("virtual", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        TRACK_STATION => Some(Arc::new(StationBlockEntity::new(position))),
        TRACK_SIGNAL => Some(Arc::new(SignalBlockEntity::new(position))),
        TRACK_OBSERVER => Some(Arc::new(TrackObserverBlockEntity::new(position))),
        BOGEY_BE => Some(Arc::new(StandardBogeyBlockEntity::new(position))),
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
        TRACK_STATION => Some(Arc::new(StationBlockEntity::read(nbt, position))),
        TRACK_SIGNAL => Some(Arc::new(SignalBlockEntity::read(nbt, position))),
        TRACK_OBSERVER => Some(Arc::new(TrackObserverBlockEntity::read(nbt, position))),
        BOGEY_BE => Some(Arc::new(StandardBogeyBlockEntity::read(nbt, position))),
        _ => None,
    }
}
