//! Create's controller rail, desk bell, peculiar bell, and haunted bell.
//!
//! Ported from `com.simibubi.create.content.redstone.rail`, `deskBell`,
//! and `content.equipment.bell` (`ControllerRailBlock`, `DeskBellBlock`,
//! `DeskBellBlockEntity`, `PeculiarBellBlock`, `HauntedBellBlock`,
//! `HauntedBellBlockEntity`, `HauntedBellPulser`, `SoulPulseEffectPacket`)
//! (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dashmap::DashMap;
use pumpkin_data::block_properties::RailShape;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::decoration::{bool_str, direction_name, facing_of, flag, set_props};
use super::logistics::inventory;
use super::wrench;
use crate::block::blocks::redstone::get_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetComparatorOutputArgs,
    GetRedstonePowerArgs, GetStateForNeighborUpdateArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::is_item;
use crate::mods::packets::write_block_pos;
use crate::world::World;

/// Block / BE / Packet IDs.
pub const CONTROLLER_RAIL: &str = "create:controller_rail";
pub const DESK_BELL: &str = "create:desk_bell";
pub const PECULIAR_BELL: &str = "create:peculiar_bell";
pub const HAUNTED_BELL: &str = "create:haunted_bell";
/// Create 6.0.10 exact BE ID for `HauntedBellBlockEntity` (`AllBlockEntityTypes.HAUNTED_BELL`).
pub const CURSED_BELL_BE: &str = "create:cursed_bell";
/// S2C `AllPackets.SOUL_PULSE`.
pub const SOUL_PULSE: &str = "create:soul_pulse";

/// `ControllerRailBlock`: maximum connected rails searched per direction.
const MAX_RAIL_SCAN: i32 = 15;
/// `ControllerRailBlock`: max reach from a single powered end.
const MAX_SINGLE_REACH: i32 = 8;
/// `DeskBellBlockEntity` signal duration (ticks).
const DESK_BELL_TICKS: i32 = 20;
/// `AbstractBellBlockEntity.RING_DURATION`.
const BELL_RING_DURATION: i32 = 74;
/// `HauntedBellBlockEntity.EFFECT_TICKS` & `RECHARGE_TICKS`.
const HAUNTED_EFFECT_TICKS: i32 = 20;
const HAUNTED_RECHARGE_TICKS: i32 = 65;

// ---------------------------------------------------------------------------
// 1. Controller Rail (`create:controller_rail`, no BlockEntity)
// ---------------------------------------------------------------------------

/// Parses `create:controller_rail`'s `shape` into Pumpkin's `RailShape`
/// so `MinecartEntity` rides it as a real rail.
#[must_use]
pub fn controller_rail_shape(block: &Block, state: BlockStateId) -> Option<RailShape> {
    if block.name != CONTROLLER_RAIL {
        return None;
    }
    Some(match mods::state_prop(state, "shape") {
        Some("east_west") => RailShape::EastWest,
        Some("ascending_east") => RailShape::AscendingEast,
        Some("ascending_west") => RailShape::AscendingWest,
        Some("ascending_north") => RailShape::AscendingNorth,
        Some("ascending_south") => RailShape::AscendingSouth,
        _ => RailShape::NorthSouth,
    })
}

fn pointing_towards(shape: &str) -> BlockDirection {
    match shape {
        "east_west" | "ascending_west" => BlockDirection::West,
        "ascending_east" => BlockDirection::East,
        "ascending_south" => BlockDirection::South,
        _ => BlockDirection::North,
    }
}

fn is_reversed_slope(shape: &str) -> bool {
    matches!(shape, "ascending_south" | "ascending_east")
}

/// `ControllerRailBlock.getAccelerationVector`: unit block offset along rail direction.
#[must_use]
pub fn acceleration_direction(state: BlockStateId) -> BlockDirection {
    let shape = mods::state_prop(state, "shape").unwrap_or("north_south");
    let backwards = flag(state, "backwards") ^ is_reversed_slope(shape);
    let pointing = pointing_towards(shape);
    if backwards {
        pointing.opposite()
    } else {
        pointing
    }
}

/// The same as the vector a furnace cart is pushed with
/// (`Vec3.atLowerCornerOf` of it).
#[must_use]
pub fn controller_rail_push(state: BlockStateId) -> Vector3<f64> {
    acceleration_direction(state).to_offset().to_f64()
}

fn rail_power_prop(state: BlockStateId) -> u8 {
    mods::state_prop(state, "power")
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0)
        .min(15)
}

fn direct_neighbor_power(world: &World, pos: &BlockPos) -> u8 {
    let mut best = 0u8;
    for dir in BlockDirection::all() {
        let n = pos.offset(dir.to_offset());
        let (b, st) = world.get_block_and_state(&n);
        best = best.max(get_redstone_power(b, st, world, &n, dir));
    }
    best.min(15)
}

/// `ControllerRailBlock.calculatePower`: direct signal or linear interpolation
/// across up to 15 connected controller rails sharing the same acceleration vector.
#[must_use]
pub fn calculate_rail_power(world: &World, pos: &BlockPos, state: BlockStateId) -> u8 {
    let direct = direct_neighbor_power(world, pos);
    if direct > 0 {
        return direct;
    }
    let acc = acceleration_direction(state);
    let (fwd_dist, fwd_power) = scan_rail_line(world, *pos, acc, acc);
    let (back_dist, back_power) = scan_rail_line(world, *pos, acc.opposite(), acc);
    interpolate_rail_power(fwd_dist, fwd_power, back_dist, back_power)
}

fn scan_rail_line(
    world: &World,
    start: BlockPos,
    step_dir: BlockDirection,
    expected_acc: BlockDirection,
) -> (i32, u8) {
    let mut cur = start;
    for dist in 1..=MAX_RAIL_SCAN {
        let mut found = None;
        let cur_shape = mods::state_prop(world.get_block_state_id(&cur), "shape").unwrap_or("");
        let allow_up = cur_shape.starts_with("ascending_");
        let offsets: &[i32] = if allow_up { &[0, -1, 1] } else { &[0, -1] };
        for &dy in offsets {
            let cand = BlockPos::new(
                cur.0.x + step_dir.to_offset().x,
                cur.0.y + dy,
                cur.0.z + step_dir.to_offset().z,
            );
            let (b, st) = world.get_block_and_state(&cand);
            if b.name == CONTROLLER_RAIL && acceleration_direction(st.id) == expected_acc {
                found = Some(cand);
                break;
            }
        }
        let Some(next) = found else {
            break;
        };
        let p = direct_neighbor_power(world, &next);
        if p > 0 {
            return (dist, p);
        }
        cur = next;
    }
    (MAX_RAIL_SCAN + 1, 0)
}

#[must_use]
pub fn interpolate_rail_power(fwd_dist: i32, fwd_power: u8, back_dist: i32, back_power: u8) -> u8 {
    if fwd_dist > MAX_SINGLE_REACH && back_dist > MAX_SINGLE_REACH {
        return 0;
    }
    if fwd_power > 0 && back_power > 0 {
        let num = f64::from(back_power) * f64::from(fwd_dist)
            + f64::from(fwd_power) * f64::from(back_dist);
        let den = f64::from(fwd_dist + back_dist);
        (num / den).ceil().clamp(0.0, 15.0) as u8
    } else if fwd_power > 0 && fwd_dist <= MAX_SINGLE_REACH {
        fwd_power
    } else if back_power > 0 && back_dist <= MAX_SINGLE_REACH {
        back_power
    } else {
        0
    }
}

/// `ControllerRailBlock.onMinecartPass`: sets velocity proportional to `power / 15`
/// or decelerates and centers the cart when unpowered or opposing direction.
pub fn on_minecart_pass(
    world: &World,
    rail_pos: &BlockPos,
    state_id: BlockStateId,
    cart_pos: Vector3<f64>,
    velocity: Vector3<f64>,
    max_speed: f64,
) -> Vector3<f64> {
    let power = rail_power_prop(state_id);
    let acc_off = acceleration_direction(state_id).to_offset();
    let acc = Vector3::new(
        f64::from(acc_off.x),
        f64::from(acc_off.y),
        f64::from(acc_off.z),
    );
    let target_speed = max_speed * (f64::from(power) / 15.0);
    let dot = velocity.x * acc.x + velocity.y * acc.y + velocity.z * acc.z;
    let speed_sq = velocity.x * velocity.x + velocity.y * velocity.y + velocity.z * velocity.z;
    let _ = world;
    if (dot >= 0.0 || speed_sq < 0.0001) && target_speed > 0.0 {
        Vector3::new(acc.x * target_speed, velocity.y, acc.z * target_speed)
    } else {
        // Decelerate and gently pull toward rail center.
        let center = rail_pos.to_centered_f64();
        Vector3::new(
            (center.x - cart_pos.x) / 16.0,
            0.0,
            (center.z - cart_pos.z) / 16.0,
        )
    }
}

fn power_str(power: u8) -> &'static str {
    const TABLE: [&str; 16] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
    ];
    TABLE[usize::from(power.min(15))]
}

/// Create's `ControllerRailBlock` (`create:controller_rail`).
pub struct ControllerRailBlock;

impl BlockMetadata for ControllerRailBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CONTROLLER_RAIL])
    }
}

impl BlockBehaviour for ControllerRailBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let dir = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let shape = match dir {
            BlockDirection::East | BlockDirection::West => "east_west",
            _ => "north_south",
        };
        let backwards = matches!(dir, BlockDirection::South | BlockDirection::East);
        let base = set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("shape", shape),
                ("backwards", bool_str(backwards)),
                ("power", "0"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        );
        let p = calculate_rail_power(args.world, args.position, base);
        set_props(args.block, base, &[("power", power_str(p))])
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let p = calculate_rail_power(args.world, args.position, state);
        if rail_power_prop(state) != p {
            let next = set_props(args.block, state, &[("power", power_str(p))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(rail_power_prop(args.state.id))
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let state = args.world.get_block_state_id(args.position);
            let shape = mods::state_prop(state, "shape").unwrap_or("north_south");
            let next = match shape {
                "north_south" => set_props(args.block, state, &[("shape", "east_west")]),
                "east_west" => set_props(args.block, state, &[("shape", "north_south")]),
                _ => set_props(
                    args.block,
                    state,
                    &[("backwards", bool_str(!flag(state, "backwards")))],
                ),
            };
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// 2. Desk Bell (`create:desk_bell`)
// ---------------------------------------------------------------------------

/// Create's `DeskBellBlockEntity` (`create:desk_bell`).
pub struct DeskBellBlockEntity {
    position: BlockPos,
    timer: AtomicI32,
    ding: AtomicBool,
}

impl DeskBellBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            timer: AtomicI32::new(0),
            ding: AtomicBool::new(false),
        }
    }

    pub fn ring(&self, world: &Arc<World>) {
        self.timer.store(DESK_BELL_TICKS, Ordering::Relaxed);
        self.ding.store(true, Ordering::Relaxed);
        let (block, state) = world.get_block_and_state(&self.position);
        if block.name == DESK_BELL && !flag(state.id, "powered") {
            let next = set_props(block, state.id, &[("powered", "true")]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            world.update_neighbors(&self.position, None);
            if let Some(f) = facing_of(state.id) {
                world.update_neighbors(&self.position.offset(f.opposite().to_offset()), None);
            }
        }
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
        world.play_sound_fine(
            Sound::BlockBellUse,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            1.0,
            1.6,
        );
    }
}

impl BlockEntity for DeskBellBlockEntity {
    fn resource_location(&self) -> &'static str {
        DESK_BELL
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let prev = self.timer.load(Ordering::Relaxed);
        if prev <= 0 {
            return;
        }
        let next_t = prev - 1;
        self.timer.store(next_t, Ordering::Relaxed);
        if next_t == 0 {
            let (block, state) = world.get_block_and_state(&self.position);
            if block.name == DESK_BELL && flag(state.id, "powered") {
                let next = set_props(block, state.id, &[("powered", "false")]);
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
                world.update_neighbors(&self.position, None);
                if let Some(f) = facing_of(state.id) {
                    world.update_neighbors(&self.position.offset(f.opposite().to_offset()), None);
                }
            }
        }
    }

    fn write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn from_nbt(_nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::new(position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        if self.ding.swap(false, Ordering::Relaxed) {
            nbt.put_bool("Ding", true);
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn desk_bell_at(world: &World, pos: &BlockPos) -> Option<Arc<DeskBellBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `DeskBellBlock` (`create:desk_bell`).
pub struct DeskBellBlock;

impl BlockMetadata for DeskBellBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[DESK_BELL])
    }
}

impl BlockBehaviour for DeskBellBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args.direction.opposite();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("powered", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(DeskBellBlockEntity::new(*args.position)));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id && flag(args.old_state_id, "powered") {
            args.world.update_neighbors(args.position, None);
            if let Some(f) = facing_of(args.old_state_id) {
                args.world
                    .update_neighbors(&args.position.offset(f.opposite().to_offset()), None);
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

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if flag(args.state.id, "powered") && facing_of(args.state.id) == Some(args.direction) {
            15
        } else {
            0
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(bell) = desk_bell_at(args.world, args.position) {
            bell.ring(args.world);
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if let Some(bell) = desk_bell_at(args.world, args.position) {
            bell.ring(args.world);
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// 3. Peculiar Bell (`create:peculiar_bell`) & Haunted Bell (`create:haunted_bell`)
// ---------------------------------------------------------------------------

/// Broadcasts S2C `SoulPulseEffectPacket` (`create:soul_pulse`).
pub fn send_soul_pulse(world: &World, pos: BlockPos, distance: i32, can_overlap: bool) {
    let mut buf = Vec::with_capacity(13);
    if write_block_pos(&mut buf, pos).is_err()
        || buf.write_i32_be(distance).is_err()
        || buf.write_bool(can_overlap).is_err()
    {
        return;
    }
    let packet = CCustomPayload::new(SOUL_PULSE, &buf);
    world.broadcast_to_chunk(pos.chunk_position(), &packet);
}

struct BellState {
    is_ringing: bool,
    ringing_ticks: i32,
    ring_dir: BlockDirection,
    send_ring_packet: bool,
    effect_ticks: i32,
}

impl Default for BellState {
    fn default() -> Self {
        Self {
            is_ringing: false,
            ringing_ticks: 0,
            ring_dir: BlockDirection::North,
            send_ring_packet: false,
            effect_ticks: 0,
        }
    }
}

/// Create's `PeculiarBellBlockEntity` (`create:peculiar_bell`) &
/// `HauntedBellBlockEntity` (`create:cursed_bell`).
pub struct CreateBellBlockEntity {
    position: BlockPos,
    haunted: bool,
    state: Mutex<BellState>,
}

impl CreateBellBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos, haunted: bool) -> Self {
        let mut st = BellState::default();
        if haunted {
            st.effect_ticks = HAUNTED_EFFECT_TICKS;
        }
        Self {
            position,
            haunted,
            state: Mutex::new(st),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos, haunted: bool) -> Self {
        let be = Self::new(position, haunted);
        if haunted {
            be.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .effect_ticks = nbt.get_int("EffectTicks").unwrap_or(0).max(0);
        }
        be
    }

    pub fn ring(&self, world: &Arc<World>, dir: BlockDirection) -> bool {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.haunted && s.is_ringing && s.ringing_ticks < HAUNTED_RECHARGE_TICKS {
            return false;
        }
        s.is_ringing = true;
        s.ringing_ticks = 0;
        s.ring_dir = dir;
        s.send_ring_packet = true;
        if self.haunted {
            s.effect_ticks = HAUNTED_EFFECT_TICKS;
        }
        drop(s);

        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
        world.play_sound_fine(
            Sound::BlockBellUse,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            if self.haunted { 4.0 } else { 2.0 },
            if self.haunted { 1.0 } else { 0.94 },
        );
        if self.haunted {
            send_soul_pulse(world, self.position, 10, false);
        }
        true
    }
}

impl BlockEntity for CreateBellBlockEntity {
    fn resource_location(&self) -> &'static str {
        if self.haunted {
            CURSED_BELL_BE
        } else {
            PECULIAR_BELL
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, _world: &Arc<World>) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.is_ringing {
            s.ringing_ticks += 1;
            if s.ringing_ticks >= BELL_RING_DURATION {
                s.is_ringing = false;
                s.ringing_ticks = 0;
            }
        }
        if s.effect_ticks > 0 {
            s.effect_ticks -= 1;
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        if self.haunted {
            nbt.put_int(
                "EffectTicks",
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .effect_ticks,
            );
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position, false)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.send_ring_packet {
            s.send_ring_packet = false;
            nbt.put_string(
                "Ringing",
                super::contraption::elevator::enum_name(s.ring_dir).to_owned(),
            );
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn bell_at(world: &World, pos: &BlockPos) -> Option<Arc<CreateBellBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

fn is_soul_fire_below(world: &World, pos: &BlockPos) -> bool {
    let below = world.get_block(&pos.down());
    below.id == Block::SOUL_FIRE.id || below.id == Block::SOUL_CAMPFIRE.id
}

/// Create's `PeculiarBellBlock` (`HAUNTED = false`) and `HauntedBellBlock` (`HAUNTED = true`).
pub struct CreateBellBlock<const HAUNTED: bool>;

impl<const HAUNTED: bool> BlockMetadata for CreateBellBlock<HAUNTED> {
    fn ids() -> Box<[BlockId]> {
        let name = if HAUNTED { HAUNTED_BELL } else { PECULIAR_BELL };
        crate::mods::ported_blocks("create", &[name])
    }
}

impl<const HAUNTED: bool> BlockBehaviour for CreateBellBlock<HAUNTED> {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked = args.direction.opposite();
        let horiz = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        let (attachment, facing) = match clicked {
            BlockDirection::Up => ("floor", horiz),
            BlockDirection::Down => ("ceiling", horiz),
            wall => ("single_wall", wall),
        };
        let target_block = if !HAUNTED
            && is_soul_fire_below(args.world, args.position)
            && let Some(hb) = Block::from_registry_key(HAUNTED_BELL)
        {
            hb
        } else {
            args.block
        };
        set_props(
            target_block,
            target_block.default_state.id,
            &[
                ("attachment", attachment),
                ("facing", direction_name(facing)),
                ("powered", "false"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(CreateBellBlockEntity::new(
                    *args.position,
                    HAUNTED,
                )));
        }
        if !HAUNTED
            && is_soul_fire_below(args.world, args.position)
            && let Some(hb) = Block::from_registry_key(HAUNTED_BELL)
        {
            let st = args.world.get_block_state_id(args.position);
            let next = set_props(
                hb,
                hb.default_state.id,
                &[
                    (
                        "attachment",
                        mods::state_prop(st, "attachment").unwrap_or("floor"),
                    ),
                    ("facing", mods::state_prop(st, "facing").unwrap_or("north")),
                    (
                        "powered",
                        mods::state_prop(st, "powered").unwrap_or("false"),
                    ),
                ],
            );
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            args.world
                .add_block_entity(Arc::new(CreateBellBlockEntity::new(*args.position, true)));
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if !HAUNTED
            && args.direction == BlockDirection::Down
            && is_soul_fire_below(args.world, args.position)
            && let Some(hb) = Block::from_registry_key(HAUNTED_BELL)
        {
            return set_props(
                hb,
                hb.default_state.id,
                &[
                    (
                        "attachment",
                        mods::state_prop(args.state_id, "attachment").unwrap_or("floor"),
                    ),
                    (
                        "facing",
                        mods::state_prop(args.state_id, "facing").unwrap_or("north"),
                    ),
                    (
                        "powered",
                        mods::state_prop(args.state_id, "powered").unwrap_or("false"),
                    ),
                ],
            );
        }
        args.state_id
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = direct_neighbor_power(args.world, args.position) > 0;
        if powered != flag(state, "powered") {
            let next = set_props(args.block, state, &[("powered", bool_str(powered))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            if powered && let Some(bell) = bell_at(args.world, args.position) {
                let facing = facing_of(state).unwrap_or(BlockDirection::North);
                let dir = match mods::state_prop(state, "attachment") {
                    Some("single_wall" | "double_wall") => facing.rotate_clockwise(),
                    _ => facing,
                };
                bell.ring(args.world, dir);
            }
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(bell) = bell_at(args.world, args.position) {
            let dir = args
                .player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction();
            if bell.ring(args.world, dir) {
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::Pass
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if let Some(bell) = bell_at(args.world, args.position) {
            let dir = args
                .player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction();
            if bell.ring(args.world, dir) {
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// `HauntedBellPulser`: sends S2C `create:soul_pulse` (distance 3) every 8 ticks
/// after a 10-tick warmup while a player holds `create:haunted_bell`.
static PULSER_WARMUP: OnceLock<DashMap<Uuid, i32>> = OnceLock::new();

pub fn tick_haunted_bell_pulser(player: &Player) {
    if player.gamemode.load() == pumpkin_util::GameMode::Spectator {
        return;
    }
    let holding = is_item(&player.inventory.held_item(), HAUNTED_BELL)
        || is_item(&player.inventory.off_hand_item(), HAUNTED_BELL);
    let map = PULSER_WARMUP.get_or_init(DashMap::new);
    if !holding {
        map.remove(&player.gameprofile.id);
        return;
    }
    let mut entry = map.entry(player.gameprofile.id).or_insert(0);
    *entry += 1;
    let ticks = *entry;
    drop(entry);
    if ticks >= 10 && (ticks == 10 || ticks % 8 == 0) {
        let world = player.world();
        let pos = BlockPos::floored_v(player.get_entity().pos.load());
        send_soul_pulse(&world, pos, 3, false);
    }
}

/// Registers the rail and bell blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(ControllerRailBlock);
    blocks.register(DeskBellBlock);
    blocks.register(CreateBellBlock::<false>);
    blocks.register(CreateBellBlock::<true>);
}

/// Factory helpers for `create:desk_bell`, `create:peculiar_bell`, `create:cursed_bell`.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        DESK_BELL => Some(Arc::new(DeskBellBlockEntity::new(position))),
        PECULIAR_BELL => Some(Arc::new(CreateBellBlockEntity::new(position, false))),
        CURSED_BELL_BE => Some(Arc::new(CreateBellBlockEntity::new(position, true))),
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
        DESK_BELL => Some(Arc::new(DeskBellBlockEntity::new(position))),
        PECULIAR_BELL => Some(Arc::new(CreateBellBlockEntity::read(nbt, position, false))),
        CURSED_BELL_BE => Some(Arc::new(CreateBellBlockEntity::read(nbt, position, true))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_rail_power_interpolates_like_create() {
        assert_eq!(interpolate_rail_power(9, 15, 9, 15), 0);
        assert_eq!(interpolate_rail_power(5, 10, 16, 0), 10);
        assert_eq!(interpolate_rail_power(16, 0, 8, 7), 7);
        // Equal distance between power 4 and power 12 -> 8.
        assert_eq!(interpolate_rail_power(4, 12, 4, 4), 8);
        // Closer to 12 (dist 2) than 4 (dist 6): ceil((4*2 + 12*6)/8) = ceil(80/8) = 10.
        assert_eq!(interpolate_rail_power(2, 12, 6, 4), 10);
    }
}
