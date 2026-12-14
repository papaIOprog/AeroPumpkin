//! Create's train track (`create:track`), Bezier curve endpoints, two-click
//! track placement, and fake track (`create:fake_track`).
//!
//! Ported from `com.simibubi.create.content.trains.track`
//! (`TrackBlock`, `TrackShape`, `TrackBlockEntity`, `TrackBlockItem`,
//! `TrackPlacement`, `FakeTrackBlock`, `FakeTrackBlockEntity`,
//! `PlaceExtendedCurvePacket`, `CurvedTrackDestroyPacket`,
//! `CurvedTrackSelectionPacket`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::graph::{self, BezierConnection, TrackNodeLocation, read_vec3_list, write_vec3_list};
use super::station;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, OnScheduledTickArgs, OnStateReplacedArgs,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::logistics::{inventory, table_cloth};
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::world::World;

/// Block / BE IDs.
pub const TRACK: &str = "create:track";
pub const FAKE_TRACK: &str = "create:fake_track";

/// C2S packet channels (`AllPackets`).
pub const PLACE_CURVED_TRACK: &str = "create:place_curved_track";
pub const DESTROY_CURVED_TRACK: &str = "create:destroy_curved_track";
pub const SELECT_CURVED_TRACK: &str = "create:select_curved_track";

/// Unit up-normal of a `TrackShape`.
#[must_use]
pub fn track_normal(state: BlockStateId) -> Vector3<f64> {
    let inv = std::f64::consts::FRAC_1_SQRT_2;
    match mods::state_prop(state, "shape") {
        Some("an") => Vector3::new(0.0, inv, inv),
        Some("as") => Vector3::new(0.0, inv, -inv),
        Some("ae") => Vector3::new(-inv, inv, 0.0),
        Some("aw") => Vector3::new(inv, inv, 0.0),
        _ => Vector3::new(0.0, 1.0, 0.0),
    }
}

/// Primary horizontal/slope axis vectors for all 19 `TrackShape` values.
#[must_use]
pub fn shape_axes(shape: &str) -> Vec<Vector3<f64>> {
    match shape {
        "zo" | "tn" | "ts" => vec![Vector3::new(0.0, 0.0, 1.0)],
        "xo" | "te" | "tw" => vec![Vector3::new(1.0, 0.0, 0.0)],
        "pd" => vec![Vector3::new(1.0, 0.0, 1.0)],
        "nd" => vec![Vector3::new(-1.0, 0.0, 1.0)],
        "an" => vec![Vector3::new(0.0, 1.0, -1.0)],
        "as" => vec![Vector3::new(0.0, 1.0, 1.0)],
        "ae" => vec![Vector3::new(1.0, 1.0, 0.0)],
        "aw" => vec![Vector3::new(-1.0, 1.0, 0.0)],
        "cr_o" => vec![Vector3::new(0.0, 0.0, 1.0), Vector3::new(1.0, 0.0, 0.0)],
        "cr_d" => vec![Vector3::new(1.0, 0.0, 1.0), Vector3::new(-1.0, 0.0, 1.0)],
        "cr_pdx" => vec![Vector3::new(1.0, 0.0, 0.0), Vector3::new(1.0, 0.0, 1.0)],
        "cr_pdz" => vec![Vector3::new(0.0, 0.0, 1.0), Vector3::new(1.0, 0.0, 1.0)],
        "cr_ndx" => vec![Vector3::new(1.0, 0.0, 0.0), Vector3::new(-1.0, 0.0, 1.0)],
        "cr_ndz" => vec![Vector3::new(0.0, 0.0, 1.0), Vector3::new(-1.0, 0.0, 1.0)],
        _ => Vec::new(),
    }
}

/// Whether `shape` is a straight axis-aligned track (`xo` or `zo`) suitable for orthogonal stations.
#[must_use]
pub fn is_orthogonal_shape(state: BlockStateId) -> bool {
    matches!(mods::state_prop(state, "shape"), Some("xo" | "zo"))
}

/// Overlay crossing combination (`TrackBlock.overlay`).
#[must_use]
pub fn overlay_shape(existing: &str, added: &str) -> Option<&'static str> {
    match (existing, added) {
        ("xo", "zo") | ("zo", "xo") => Some("cr_o"),
        ("pd", "nd") | ("nd", "pd") => Some("cr_d"),
        ("xo", "pd") | ("pd", "xo") => Some("cr_pdx"),
        ("zo", "pd") | ("pd", "zo") => Some("cr_pdz"),
        ("xo", "nd") | ("nd", "xo") => Some("cr_ndx"),
        ("zo", "nd") | ("nd", "zo") => Some("cr_ndz"),
        _ => None,
    }
}

/// Computes the `(start, end)` `TrackNodeLocation` pairs for a track block at `pos`.
#[must_use]
pub fn track_endpoints(
    pos: BlockPos,
    state: BlockStateId,
    dim: &str,
) -> Vec<(TrackNodeLocation, TrackNodeLocation)> {
    let shape = mods::state_prop(state, "shape").unwrap_or("none");
    let center = Vector3::new(
        f64::from(pos.0.x) + 0.5,
        f64::from(pos.0.y),
        f64::from(pos.0.z) + 0.5,
    );
    shape_axes(shape)
        .into_iter()
        .map(|axis| {
            let half = axis * 0.5;
            (
                TrackNodeLocation::from_world_pos(center - half, dim),
                TrackNodeLocation::from_world_pos(center + half, dim),
            )
        })
        .collect()
}

/// Picks a `TrackShape` from a horizontal look direction.
#[must_use]
pub const fn shape_for_facing(dir: BlockDirection) -> &'static str {
    match dir {
        BlockDirection::East | BlockDirection::West => "xo",
        _ => "zo",
    }
}

// ---------------------------------------------------------------------------
// TrackBlockEntity (`create:track`, present when `turn=true`)
// ---------------------------------------------------------------------------

struct TrackBeData {
    connections: HashMap<BlockPos, BezierConnection>,
    tilt: Option<f64>,
    lazy_tick: i32,
}

/// Create's `TrackBlockEntity` (`create:track`).
pub struct TrackBlockEntity {
    position: BlockPos,
    data: Mutex<TrackBeData>,
}

impl TrackBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(TrackBeData {
                connections: HashMap::new(),
                tilt: None,
                lazy_tick: 0,
            }),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = nbt.get_list("Connections") {
            for tag in list {
                if let Some(c) = tag.extract_compound()
                    && let Some(bez) = BezierConnection::read_nbt(c, position)
                {
                    let partner = bez.be_positions[1];
                    d.connections.insert(partner, bez);
                }
            }
        }
        d.tilt = nbt.get_double("Smoothing");
        drop(d);
        be
    }

    pub fn add_connection(&self, world: &Arc<World>, conn: BezierConnection) {
        let partner = conn.be_positions[1];
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connections
            .insert(partner, conn);
        self.sync(world);
    }

    pub fn remove_connection(
        &self,
        world: &Arc<World>,
        partner: BlockPos,
    ) -> Option<BezierConnection> {
        let (removed, empty) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let r = d.connections.remove(&partner);
            (r, d.connections.is_empty())
        };
        if empty {
            let (block, state) = world.get_block_and_state(&self.position);
            if block.name == TRACK && mods::state_prop(state.id, "turn") == Some("true") {
                let next = set_props(block, state.id, &[("turn", "false")]);
                world.remove_block_entity(&self.position);
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
                table_cloth::send_remove_be(world, self.position);
            }
        } else if removed.is_some() {
            self.sync(world);
        }
        removed
    }

    #[must_use]
    pub fn primary_connections(&self) -> Vec<BezierConnection> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connections
            .values()
            .filter(|c| c.primary)
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn all_partners(&self) -> Vec<BlockPos> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connections
            .keys()
            .copied()
            .collect()
    }

    fn refresh_fake_tracks(&self, world: &Arc<World>) {
        let Some(fake_block) = Block::from_registry_key(FAKE_TRACK) else {
            return;
        };
        let curves = self.primary_connections();
        for bez in curves {
            let steps = (bez.length().ceil() as i32).clamp(2, 48);
            for i in 1..steps {
                let t = f64::from(i) / f64::from(steps);
                let p = bez.position_at(t);
                let bp = BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
                if bp == bez.be_positions[0] || bp == bez.be_positions[1] {
                    continue;
                }
                let (b, st) = world.get_block_and_state(&bp);
                if b.name == FAKE_TRACK {
                    if let Some(fbe) = fake_track_at(world, &bp) {
                        fbe.keep_alive();
                    }
                } else if st.replaceable() && b.is_air() {
                    world.set_block_state(&bp, fake_block.default_state.id, BlockFlags::NOTIFY_ALL);
                }
            }
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for TrackBlockEntity {
    fn resource_location(&self) -> &'static str {
        TRACK
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let do_lazy = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            d.lazy_tick += 1;
            if d.lazy_tick >= 100 {
                d.lazy_tick = 0;
                true
            } else {
                false
            }
        };
        if do_lazy {
            self.refresh_fake_tracks(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list: Vec<NbtTag> = d
            .connections
            .values()
            .map(|c| NbtTag::Compound(c.write_nbt(self.position)))
            .collect();
        nbt.put("Connections", NbtTag::List(list));
        if let Some(tilt) = d.tilt {
            nbt.put_double("Smoothing", tilt);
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
pub fn track_be_at(world: &World, pos: &BlockPos) -> Option<Arc<TrackBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `TrackBlock` (`create:track`).
pub struct TrackBlock;

impl BlockMetadata for TrackBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[TRACK])
    }
}

impl BlockBehaviour for TrackBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let shape = shape_for_facing(facing);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("shape", shape),
                ("turn", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if mods::state_prop(state, "turn") == Some("true")
            && args.world.get_block_entity(args.position).is_none()
        {
            args.world
                .add_block_entity(Arc::new(TrackBlockEntity::new(*args.position)));
        }
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        graph::propagate_rail_added(args.world, *args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            if let Some(be) = track_be_at(args.world, args.position) {
                for partner in be.all_partners() {
                    if let Some(pbe) = track_be_at(args.world, &partner) {
                        pbe.remove_connection(args.world, *args.position);
                    }
                }
            }
            graph::propagate_rail_removed(args.world, *args.position, args.old_state_id);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        // While a station is assembling, clicking a track with railway_casing places/cycles bogeys.
        if station::try_track_assembly_click(
            args.world,
            *args.position,
            args.player,
            args.item_stack,
        ) {
            return BlockActionResult::Success;
        }
        // Overlay crossing when placing a track onto an existing track.
        if is_item(args.item_stack, TRACK) && !args.player.get_entity().is_sneaking() {
            let state = args.world.get_block_state_id(args.position);
            let existing = mods::state_prop(state, "shape").unwrap_or("none");
            let added = shape_for_facing(
                args.player
                    .get_entity()
                    .get_horizontal_facing()
                    .to_block_direction(),
            );
            if let Some(combined) = overlay_shape(existing, added) {
                let next = set_props(args.block, state, &[("shape", combined)]);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                graph::propagate_rail_added(args.world, *args.position);
                if args.player.gamemode.load() != GameMode::Creative {
                    args.item_stack.decrement(1);
                }
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// FakeTrackBlock (`create:fake_track`)
// ---------------------------------------------------------------------------

/// Create's `FakeTrackBlockEntity` (`create:fake_track`).
pub struct FakeTrackBlockEntity {
    position: BlockPos,
    keep_alive: AtomicI32,
    ticks: AtomicI32,
}

impl FakeTrackBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            keep_alive: AtomicI32::new(3),
            ticks: AtomicI32::new(0),
        }
    }

    pub fn keep_alive(&self) {
        self.keep_alive.store(3, Ordering::Relaxed);
    }
}

impl BlockEntity for FakeTrackBlockEntity {
    fn resource_location(&self) -> &'static str {
        FAKE_TRACK
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let t = self.ticks.fetch_add(1, Ordering::Relaxed) + 1;
        if t < 200 {
            return;
        }
        self.ticks.store(0, Ordering::Relaxed);
        let left = self.keep_alive.fetch_sub(1, Ordering::Relaxed) - 1;
        if left <= 0 {
            world.set_block_state(
                &self.position,
                Block::AIR.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }
    }

    fn write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn from_nbt(_nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::new(position)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn fake_track_at(world: &World, pos: &BlockPos) -> Option<Arc<FakeTrackBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `FakeTrackBlock` (`create:fake_track`).
pub struct FakeTrackBlock;

impl BlockMetadata for FakeTrackBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[FAKE_TRACK])
    }
}

impl BlockBehaviour for FakeTrackBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FakeTrackBlockEntity::new(*args.position)));
        }
    }
}

// ---------------------------------------------------------------------------
// TrackBlockItem two-click curve/straight placement + C2S Curve Packets
// ---------------------------------------------------------------------------

/// Create's `TrackBlockItem` (`create:track`): two-click straight & curved placement.
pub struct TrackBlockItem;

impl ItemMetadata for TrackBlockItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[TRACK])
    }
}

impl ItemBehaviour for TrackBlockItem {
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
        let Some(comp_id) = mods::data_component_type_id(super::TRACK_CONNECTING_FROM) else {
            return BlockActionResult::Pass;
        };
        let world = player.world();
        if player.get_entity().is_sneaking() {
            if item.get_modded_component(comp_id).is_some() {
                item.remove_modded_component(comp_id);
                return BlockActionResult::Success;
            }
            return BlockActionResult::Pass;
        }

        // Second click: connect from stored start track to `location + face` (or existing track).
        if let Some(NbtTag::Compound(from)) = item.get_modded_component(comp_id).cloned()
            && let Some(pos1) = inventory::read_block_pos(&from, "pos")
            && let Some(axis1) = from.get_list("axis").and_then(read_vec3_list)
            && let Some(normal1) = from.get_list("normal").and_then(read_vec3_list)
            && let Some(start1) = from.get_list("end").and_then(read_vec3_list)
        {
            let pos2 = if block.name == TRACK {
                location
            } else {
                location.offset(face.to_offset())
            };
            if pos2 == pos1 {
                item.remove_modded_component(comp_id);
                return BlockActionResult::Success;
            }
            let delta = Vector3::new(
                f64::from(pos2.0.x - pos1.0.x),
                f64::from(pos2.0.y - pos1.0.y),
                f64::from(pos2.0.z - pos1.0.z),
            );
            let dist = (delta.x * delta.x + delta.y * delta.y + delta.z * delta.z).sqrt();
            if !(1.5..=34.0).contains(&dist) {
                item.remove_modded_component(comp_id);
                return BlockActionResult::Consume;
            }
            let Some(track_block) = Block::from_registry_key(TRACK) else {
                return BlockActionResult::Pass;
            };
            let facing2 = player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction();
            let shape2 = shape_for_facing(facing2);
            // Place end track if not already a track.
            if world.get_block(&pos2).name == TRACK {
                let st2 = world.get_block_state_id(&pos2);
                let with_turn = set_props(track_block, st2, &[("turn", "true")]);
                world.set_block_state(&pos2, with_turn, BlockFlags::NOTIFY_ALL);
            } else {
                let st2 = set_props(
                    track_block,
                    track_block.default_state.id,
                    &[
                        ("shape", shape2),
                        ("turn", "true"),
                        ("waterlogged", "false"),
                    ],
                );
                world.set_block_state(&pos2, st2, BlockFlags::NOTIFY_ALL);
            }
            let st1 = world.get_block_state_id(&pos1);
            if Block::from_state_id(st1).name == TRACK {
                let with_turn = set_props(track_block, st1, &[("turn", "true")]);
                world.set_block_state(&pos1, with_turn, BlockFlags::NOTIFY_ALL);
            }
            if world.get_block_entity(&pos1).is_none() {
                world.add_block_entity(Arc::new(TrackBlockEntity::new(pos1)));
            }
            if world.get_block_entity(&pos2).is_none() {
                world.add_block_entity(Arc::new(TrackBlockEntity::new(pos2)));
            }

            let axis2 = shape_axes(shape2)
                .into_iter()
                .next()
                .unwrap_or_else(|| Vector3::new(0.0, 0.0, 1.0));
            let axis2 = if axis2.x * delta.x + axis2.z * delta.z > 0.0 {
                axis2 * -1.0
            } else {
                axis2
            };
            let start2 = Vector3::new(
                f64::from(pos2.0.x) + 0.5,
                f64::from(pos2.0.y),
                f64::from(pos2.0.z) + 0.5,
            );
            let conn = BezierConnection {
                be_positions: [pos1, pos2],
                starts: [start1, start2],
                axes: [axis1, axis2],
                normals: [normal1, Vector3::new(0.0, 1.0, 0.0)],
                primary: true,
                has_girder: false,
                material: "create:andesite".to_owned(),
                smoothing: None,
            };
            let sec = conn.secondary();
            if let Some(be1) = track_be_at(&world, &pos1) {
                be1.add_connection(&world, conn);
            }
            if let Some(be2) = track_be_at(&world, &pos2) {
                be2.add_connection(&world, sec);
            }
            graph::propagate_rail_added(&world, pos1);
            graph::propagate_rail_added(&world, pos2);
            item.remove_modded_component(comp_id);
            if player.gamemode.load() != GameMode::Creative {
                let cost = (dist.ceil() as u8).clamp(1, item.item_count);
                item.decrement(cost);
            }
            return BlockActionResult::Success;
        }

        // First click on existing non-crossing track starts curve placement.
        if block.name == TRACK {
            let state = world.get_block_state_id(&location);
            let shape = mods::state_prop(state, "shape").unwrap_or("none");
            let axes = shape_axes(shape);
            if axes.len() == 1 {
                let axis = axes[0];
                let normal = track_normal(state);
                let end = Vector3::new(
                    f64::from(location.0.x) + 0.5,
                    f64::from(location.0.y),
                    f64::from(location.0.z) + 0.5,
                );
                let mut tag = NbtCompound::new();
                inventory::write_block_pos(&mut tag, "pos", location);
                tag.put("axis", write_vec3_list(axis));
                tag.put("normal", write_vec3_list(normal));
                tag.put("end", write_vec3_list(end));
                item.set_modded_component(comp_id, NbtTag::Compound(tag));
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::Pass
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// C2S `create:place_curved_track` (`PlaceExtendedCurvePacket`).
pub fn handle_place_extended_curve(player: &Player, mut data: &[u8]) {
    let Ok(main_hand) = data.get_bool() else {
        return;
    };
    let Ok(ctrl_down) = data.get_bool() else {
        return;
    };
    let Some(comp_id) = mods::data_component_type_id(super::TRACK_EXTEND_CURVE) else {
        return;
    };
    if !main_hand {
        return;
    }
    let slot = player.inventory.get_selected_slot() as usize;
    let held = player.inventory.get_stack(slot);
    if !is_item(&held, TRACK) {
        return;
    }
    let mut updated = held;
    if ctrl_down {
        updated.set_modded_component(comp_id, NbtTag::Byte(1));
    } else {
        updated.remove_modded_component(comp_id);
    }
    player.inventory.set_stack(slot, updated);
}

/// C2S `create:destroy_curved_track` (`CurvedTrackDestroyPacket`).
pub fn handle_destroy_curved_track(player: &Player, mut data: &[u8]) {
    let Ok(pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(target_pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(sound_source) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(_wrench) = data.get_bool() else {
        return;
    };
    if player.gamemode.load() == GameMode::Spectator {
        return;
    }
    let world = player.world();
    let removed = track_be_at(&world, &pos).and_then(|be| be.remove_connection(&world, target_pos));
    if let Some(target_be) = track_be_at(&world, &target_pos) {
        target_be.remove_connection(&world, pos);
    }
    if removed.is_some() {
        let st = world.get_block_state_id(&pos);
        graph::propagate_rail_removed(&world, pos, st);
        graph::propagate_rail_added(&world, pos);
        world.play_sound_fine(
            Sound::BlockMetalBreak,
            SoundCategory::Blocks,
            &sound_source.to_centered_f64(),
            1.0,
            1.0,
        );
    }
}

/// C2S `create:select_curved_track` (`CurvedTrackSelectionPacket`).
pub fn handle_select_curved_track(player: &Player, mut data: &[u8]) {
    let Ok(pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(target_pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(front) = data.get_bool() else {
        return;
    };
    let Ok(segment) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(slot_raw) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(slot) = usize::try_from(slot_raw) else {
        return;
    };
    if slot >= 36 {
        return;
    }
    let held = player.inventory.get_stack(slot);
    if !station::is_track_targeting_item(&held) {
        return;
    }
    let mut updated = held;
    if let Some(id) = mods::data_component_type_id(super::TARGET_SELECTED_POS) {
        updated.set_modded_component(id, NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]));
    }
    if let Some(id) = mods::data_component_type_id(super::TARGET_SELECTED_DIR) {
        updated.set_modded_component(id, NbtTag::Byte(i8::from(front)));
    }
    if let Some(id) = mods::data_component_type_id(super::TARGET_BEZIER) {
        let mut c = NbtCompound::new();
        inventory::write_block_pos(&mut c, "curve_target", target_pos);
        c.put_int("segment", segment);
        updated.set_modded_component(id, NbtTag::Compound(c));
    }
    player.inventory.set_stack(slot, updated);
}

#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        TRACK => Some(Arc::new(TrackBlockEntity::new(position))),
        FAKE_TRACK => Some(Arc::new(FakeTrackBlockEntity::new(position))),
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
        TRACK => Some(Arc::new(TrackBlockEntity::read(nbt, position))),
        FAKE_TRACK => Some(Arc::new(FakeTrackBlockEntity::new(position))),
        _ => None,
    }
}
