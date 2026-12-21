//! Simulated's sensors: blocks that read a contraption's motion and answer
//! with redstone.
//!
//! The altitude sensor gives the height it is at, the velocity sensor its
//! speed along its axis, and the gimbal sensor how far it leans from level,
//! on each side. `S:` is `dev.simulated_team.simulated.content.blocks.
//! {altitude_sensor, velocity_sensor, gimbal_sensor}`.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::{Axis, HorizontalAxis, HorizontalFacing};
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetRedstonePowerArgs, OnPlaceArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::packets::read_block_pos;
use crate::mods::simulated::directional_axis::{axis_direction, facing, placed, with};
use crate::world::World;
use crate::world::sublevel::{Motion, rotate};

/// `S:VelocitySensorBlockEntity.getGlobalVelocity`: a pose a game tick
/// apart gives a speed per second.
const TICKS_PER_SECOND: f64 = 20.0;

/// `S:VelocitySensorBlockEntity.tick`: slower than this reads as still.
const STILL_SPEED: f32 = 0.05;

/// The sensors' block entity types, as the clients name them.
pub const ALTITUDE: &str = "simulated:altitude_sensor";
pub const VELOCITY: &str = "simulated:velocity_sensor";
pub const GIMBAL: &str = "simulated:gimbal_sensor";

/// `S:AltitudeSensorBlockEntity.getSignal`: `Math.round(getValue() * 15)`,
/// the value being how far `height` lies between the sensor's `low` and
/// `high` signal, over the world's build height.
#[must_use]
fn altitude_signal(height: f32, min: f32, max: f32, low: f32, high: f32) -> u8 {
    // `Mth.map`.
    let normal = 0.0 + (height - min) * 1.0 / (max - min);
    let value = ((normal - low) / (high - low)).clamp(0.0, 1.0);
    (value * 15.0 + 0.5).floor() as u8
}

/// `S:VelocitySensorBlockEntity.tick`: the speed of the block along its
/// axis, `moved` being where it went in a tick and `normal` the axis turned
/// as the sub-level is, and the strength that makes on a sensor whose full
/// strength is the signed `speed`.
#[must_use]
fn velocity_strength(moved: Vector3<f64>, normal: Vector3<f64>, speed: f32) -> (f32, i32) {
    let dot = (moved.dot(&normal) * TICKS_PER_SECOND) as f32;
    let adjusted = if dot.abs() > STILL_SPEED { dot } else { 0.0 };
    let strength = ((adjusted / speed) * 15.0).clamp(-15.0, 15.0) as i32;
    (adjusted, strength)
}

/// `S:VelocitySensorBlockEntity.tick`: `POWERED` for a signed strength: at
/// rest 0, a negative strength 1, a positive one 2.
#[must_use]
const fn powered_of(strength: i32) -> &'static str {
    match strength.signum() {
        -1 => "1",
        1 => "2",
        _ => "0",
    }
}

/// `S:GimbalSensorBlockEntity.tick`: how far a sub-level turned
/// `orientation`, a quaternion `(x, y, z, w)`, is from level: the angle
/// its down hangs towards the east, and towards the south.
#[must_use]
fn lean(orientation: [f32; 4]) -> (f64, f64) {
    // `transformInverse`: the conjugate turn.
    let [x, y, z, w] = orientation;
    let down = rotate([-x, -y, -z, w], Vector3::new(0.0, -1.0, 0.0));
    let south = if down.y < 0.0 || down.z * down.z > 0.001 {
        down.z.atan2(-down.y)
    } else {
        0.0
    };
    let east = if down.y < 0.0 || down.x * down.x > 0.001 {
        down.x.atan2(-down.y)
    } else {
        0.0
    };
    (east, south)
}

/// `S:GimbalSensorBlockEntity.setPower`: the power a lean of `angle`
/// radians gives on a side whose ring stops at `limit` degrees.
#[must_use]
fn lean_power(angle: f64, limit: i32) -> u8 {
    if limit == 0 {
        return 0;
    }
    let scaled = 14.5 * angle / f64::from(limit).to_radians() + 0.5;
    scaled.trunc().clamp(0.0, 15.0) as u8
}

/// Tells the clients what the block entity at `position` remembers.
fn sync(world: &World, position: &BlockPos) {
    if let Some(entity) = world.get_block_entity(position) {
        world.update_block_entity(&entity);
    }
}

/// Whether a state has the `axis_along_first` property set.
fn along_first(state: BlockStateId) -> bool {
    mods::state_prop(state, "axis_along_first") == Some("true")
}

/// Simulated's `AltitudeSensorBlock`, a `FaceAttachedHorizontalDirectionalBlock`.
pub struct AltitudeSensorBlock;

impl BlockMetadata for AltitudeSensorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:altitude_sensor"])
    }
}

impl BlockBehaviour for AltitudeSensorBlock {
    /// `getStateForPlacement`: on the floor, unless the player clicked the
    /// underside of a block, then the ceiling, or a side, then the wall,
    /// facing the way the player clicked.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut facing = args.player.get_entity().get_horizontal_facing().opposite();
        // `direction` is the way to the block the sensor goes against, the
        // other way round from the face the player clicked.
        let face = match args.direction {
            BlockDirection::Up => "ceiling",
            direction if direction.is_horizontal() => {
                facing = direction
                    .opposite()
                    .to_horizontal_facing()
                    .unwrap_or(facing);
                "wall"
            }
            _ => "floor",
        };
        let facing = match facing {
            HorizontalFacing::North => "north",
            HorizontalFacing::South => "south",
            HorizontalFacing::West => "west",
            HorizontalFacing::East => "east",
        };
        mods::state_with(
            args.block,
            &[("face", face), ("facing", facing), ("dial", "linear")],
        )
        .map_or(args.block.default_state.id, |state| state.id)
    }

    /// `useItemOn`: anything but the wrench opens the sensor's screen on
    /// the client, and the server has nothing to do. The wrench is
    /// `onWrenched`: on the side the dial looks at it swaps the dial between
    /// a line and a circle, and otherwise turns the sensor.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::SuccessServer;
        }
        if args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        let state = args.world.get_block_state_id(args.position);
        if facing(state) != Some(*args.hit.face) {
            return wrench::use_on(&args);
        }
        if !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let dial = if mods::state_prop(state, "dial") == Some("radial") {
            "linear"
        } else {
            "radial"
        };
        if let Some(next) = with(args.block, state, "dial", dial) {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
        wrench::rotate_sound(args.world, args.position);
        BlockActionResult::SuccessServer
    }

    /// `canConnectRedstone`: redstone dust points at it from every side.
    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    /// `getSignal`: the height the sensor last read, on redstone's scale.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return 0;
        };
        AltitudeSensorBlockEntity::of(&entity).map_or(0, AltitudeSensorBlockEntity::signal)
    }

    /// `getDirectSignal`: only the block below takes it through blocks.
    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if args.direction == BlockDirection::Up {
            self.get_weak_redstone_power(args)
        } else {
            0
        }
    }
}

/// What the altitude sensor remembers: `highSignal`, `lowSignal`, and the
/// `signal` it last gave.
struct AltitudeData {
    high_signal: f32,
    low_signal: f32,
    signal: u8,
}

impl AltitudeData {
    /// `ConfigureAltitudeSensorPacket`'s constructor keeps the range to
    /// between 0 and 1.
    const fn set_range(&mut self, high: f32, low: f32) {
        self.high_signal = high.clamp(0.0, 1.0);
        self.low_signal = low.clamp(0.0, 1.0);
    }
}

/// Simulated's `AltitudeSensorBlockEntity`.
pub struct AltitudeSensorBlockEntity {
    position: BlockPos,
    data: Mutex<AltitudeData>,
}

impl AltitudeSensorBlockEntity {
    /// A fresh sensor at `position`, as placing one leaves it.
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(AltitudeData {
                high_signal: 1.0,
                low_signal: 0.0,
                signal: 0,
            }),
        }
    }

    /// The sensor behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> MutexGuard<'_, AltitudeData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `signal`: the height the sensor read at its last tick.
    fn signal(&self) -> u8 {
        self.lock().signal
    }

    /// `getSignal` for the height the sensor is at: the middle of its
    /// block, where its sub-level shows it.
    fn read(&self, world: &World, position: &BlockPos) -> u8 {
        let (high, low) = {
            let data = self.lock();
            (data.high_signal, data.low_signal)
        };
        let height = world
            .sublevel_motion(position)
            .map_or(f64::from(position.0.y) + 0.5, |motion| motion.now.y);
        let (min, max) = world.build_limits();
        altitude_signal(height as f32, min, max, low, high)
    }
}

impl BlockEntity for AltitudeSensorBlockEntity {
    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_float("high_signal", data.high_signal);
        nbt.put_float("low_signal", data.low_signal);
    }

    /// `read`.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let sensor = Self::new(position);
        sensor.lock().set_range(
            nbt.get_float("high_signal").unwrap_or(1.0),
            nbt.get_float("low_signal").unwrap_or(0.0),
        );
        sensor
    }

    /// `tick`: when the height it reads changes, the neighbours hear of it,
    /// and the block below.
    fn tick(&self, world: &Arc<World>) {
        let signal = self.read(world, &self.position);
        let changed = {
            let mut data = self.lock();
            std::mem::replace(&mut data.signal, signal) != signal
        };
        if changed {
            world.update_neighbors(&self.position, None);
            world.update_neighbors(&self.position.down(), None);
        }
    }

    fn resource_location(&self) -> &'static str {
        ALTITUDE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`: what the client draws the dial by.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `S:SimBlockEntityConfigurationPacket.maxRangeSqr`: the squared distance
/// from the player's eyes to the bottom middle of the block, within which
/// they may set a block's values.
const CONFIGURE_RANGE_SQUARED: f64 = 20.0;

/// `S:ConfigureAltitudeSensorPacket` (`simulated:configure_altitude_sensor`):
/// the block, then its high and its low signal.
pub fn configure_altitude(player: &Arc<Player>, data: &[u8]) {
    let float = |at: usize| {
        data.get(at..at + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(f32::from_be_bytes)
    };
    let (Some(position), Some(high), Some(low)) = (read_block_pos(data, 0), float(8), float(12))
    else {
        return;
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position())
        || !world.block_within_squared_range(player, &position, CONFIGURE_RANGE_SQUARED)
    {
        return;
    }
    let Some(entity) = world.get_block_entity(&position) else {
        return;
    };
    let Some(sensor) = AltitudeSensorBlockEntity::of(&entity) else {
        return;
    };
    sensor.lock().set_range(high, low);
    // `notifyUpdate`: the clients hear of the range, and the neighbours of
    // the signal it makes.
    world.update_block_entity(&entity);
    world.update_neighbors(&position, None);
    world.update_neighbors(&position.down(), None);
}

/// Simulated's `VelocitySensorBlock`, an `AbstractDirectionalAxisBlock`.
pub struct VelocitySensorBlock;

impl BlockMetadata for VelocitySensorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:velocity_sensor"])
    }
}

impl BlockBehaviour for VelocitySensorBlock {
    /// `getStateForPlacement`: the sensor faces the face the player
    /// clicked, `direction` being the way to the block behind it; with
    /// `POWERED` at rest.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        placed(
            args.block,
            args.direction.opposite(),
            entity.get_horizontal_facing(),
            entity.is_sneaking(),
        )
        .and_then(|state| with(args.block, state.id, "powered", "0"))
        .unwrap_or(args.block.default_state.id)
    }

    /// The wrench turns it.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            wrench::use_on(&args)
        } else {
            BlockActionResult::PassToDefaultBlockAction
        }
    }

    /// `canConnectRedstone`: redstone dust points at it from along its axis.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        sensor_axis(args.state.id) == args.direction.to_axis()
    }

    /// `getSignal`: the strength, out of the side the motion goes.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let axis = axis_direction(
            facing(args.state.id).unwrap_or(BlockDirection::Up),
            along_first(args.state.id),
        );
        let out = match mods::state_prop(args.state.id, "powered") {
            Some("1") => axis,
            Some("2") => axis.opposite(),
            _ => return 0,
        };
        if args.direction != out {
            return 0;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return 0;
        };
        VelocitySensorBlockEntity::of(&entity).map_or(0, VelocitySensorBlockEntity::strength)
    }

    /// `getDirectSignal`: only on a wall, and only where the bar lies
    /// across the wall, does the block above take the signal through
    /// blocks; standing upright, the bar is in the way.
    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let on_a_wall = facing(args.state.id).is_some_and(|facing| facing.is_horizontal());
        if on_a_wall && sensor_axis(args.state.id) != Axis::Y {
            self.get_weak_redstone_power(args)
        } else {
            0
        }
    }

    /// `C:ScrollValueBehaviour.setValueSettings`: the board's value is the
    /// speed that reads as full strength, and its row says whether the
    /// speed is measured towards the axis or away from it.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(sensor) = VelocitySensorBlockEntity::of(&entity) else {
            return;
        };
        let (value, towards) = (args.settings.value.clamp(1, 50), args.settings.row == 1);
        let changed = {
            let mut data = sensor.lock();
            let changed = data.speed != value || data.towards != towards;
            data.speed = value;
            data.towards = towards;
            changed
        };
        if changed {
            feedback_sound(args.world, args.position);
        }
    }
}

/// What the velocity sensor remembers: `adjustedVelocity`,
/// `signedRedstoneStrength`, and its scroll value: the `speed` that reads
/// as full strength, and whether that is `towards` its axis.
struct VelocityData {
    adjusted_velocity: f32,
    signed_redstone_strength: i32,
    speed: i32,
    towards: bool,
    /// Whether the sensor has yet to tell the client what it reads.
    unread: bool,
}

/// Simulated's `VelocitySensorBlockEntity`.
pub struct VelocitySensorBlockEntity {
    position: BlockPos,
    data: Mutex<VelocityData>,
}

impl VelocitySensorBlockEntity {
    /// A fresh sensor at `position`, as placing one leaves it.
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(VelocityData {
                adjusted_velocity: 0.0,
                signed_redstone_strength: 0,
                speed: 10,
                towards: false,
                unread: true,
            }),
        }
    }

    /// The sensor behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> MutexGuard<'_, VelocityData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getRedstoneStrength`: the strength, whichever way the motion goes.
    fn strength(&self) -> u8 {
        self.lock().signed_redstone_strength.unsigned_abs() as u8
    }

    /// The strength for a sub-level's `motion`: its speed along the axis
    /// of the sensor's `state`, towards or away from it by the scroll
    /// value's sign.
    fn strength_from(&self, motion: &Motion, state: BlockStateId) -> (f32, i32) {
        let axis = axis_direction(
            facing(state).unwrap_or(BlockDirection::Up),
            along_first(state),
        );
        let normal = rotate(motion.orientation, axis.to_offset().to_f64());
        let speed = {
            let data = self.lock();
            if data.towards {
                data.speed
            } else {
                -data.speed
            }
        };
        velocity_strength(motion.now.sub(&motion.before), normal, speed as f32)
    }
}

impl BlockEntity for VelocitySensorBlockEntity {
    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_float("AdjustedVelocity", data.adjusted_velocity);
        nbt.put_int("SignedRedstoneStrength", data.signed_redstone_strength);
        nbt.put_int("ScrollValue", data.speed);
        nbt.put_bool("ScrollValueTowards", data.towards);
    }

    /// `read`. Sable clamps the strength with its bounds swapped, which
    /// reads 15 until the next tick; it is read as kept here.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let sensor = Self::new(position);
        let mut data = sensor.lock();
        data.adjusted_velocity = nbt.get_float("AdjustedVelocity").unwrap_or(0.0);
        data.signed_redstone_strength = nbt
            .get_int("SignedRedstoneStrength")
            .unwrap_or(0)
            .clamp(-15, 15);
        data.speed = nbt.get_int("ScrollValue").unwrap_or(10).clamp(1, 50);
        data.towards = nbt.get_bool("ScrollValueTowards").unwrap_or(false);
        drop(data);
        sensor
    }

    /// `tick` on the server: the speed of the sub-level the sensor is on,
    /// and the strength that makes; on the ground it is still. When the
    /// strength changes, the block's `POWERED` follows and the neighbours
    /// along its axis hear of it. The client spins its fan by what the
    /// sensor reads, and is told when that changes.
    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let (adjusted, strength) = world
            .sublevel_motion(&self.position)
            .map_or((0.0, 0), |motion| self.strength_from(&motion, state));
        let (strength_changed, read_changed) = {
            let mut data = self.lock();
            let strength_changed = data.signed_redstone_strength != strength;
            let read_changed =
                strength_changed || data.adjusted_velocity != adjusted || data.unread;
            data.signed_redstone_strength = strength;
            data.adjusted_velocity = adjusted;
            data.unread = false;
            (strength_changed, read_changed)
        };
        if strength_changed {
            if let Some(next) = with(
                Block::from_state_id(state),
                state,
                "powered",
                powered_of(strength),
            ) {
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            }
            let axis = axis_direction(
                facing(state).unwrap_or(BlockDirection::Up),
                along_first(state),
            );
            world.update_neighbors(&self.position, None);
            world.update_neighbors(&self.position.offset(axis.to_offset()), None);
            world.update_neighbors(&self.position.offset(axis.opposite().to_offset()), None);
        }
        if read_changed {
            sync(world, &self.position);
        }
    }

    fn resource_location(&self) -> &'static str {
        VELOCITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The axis of the velocity sensor in `state`, `AbstractDirectionalAxisBlock.getAxis`.
fn sensor_axis(state: BlockStateId) -> Axis {
    axis_direction(
        facing(state).unwrap_or(BlockDirection::Up),
        along_first(state),
    )
    .to_axis()
}

/// Simulated's `GimbalSensorBlock`.
pub struct GimbalSensorBlock;

impl BlockMetadata for GimbalSensorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:gimbal_sensor"])
    }
}

impl BlockBehaviour for GimbalSensorBlock {
    /// `getStateForPlacement`: its axis runs across the way the player looks.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let across = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .rotate_clockwise()
            .to_axis();
        let axis = match across {
            HorizontalAxis::X => "x",
            HorizontalAxis::Z => "z",
        };
        mods::state_with(args.block, &[("axis", axis)])
            .map_or(args.block.default_state.id, |state| state.id)
    }

    /// The wrench turns it: from above or below that turns its axis over.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            wrench::use_on(&args)
        } else {
            BlockActionResult::PassToDefaultBlockAction
        }
    }

    /// `canConnectRedstone`: redstone dust points at it from every side.
    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    /// `getSignal`: the lean felt on the side across the one asked.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return 0;
        };
        GimbalSensorBlockEntity::of(&entity)
            .map_or(0, |sensor| sensor.power(args.direction.opposite()))
    }

    /// `C:GimbalSensorScrollValueBehaviour.setValueSettings`: the board's
    /// value is the angle a ring stops at, negated on its first row. Which
    /// ring is the block's axis: the server never sees the side the box was
    /// used on, and goes by its default, the north side's.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(sensor) = GimbalSensorBlockEntity::of(&entity) else {
            return;
        };
        let limit = args.settings.value.max(0);
        let limit = if args.settings.row == 0 {
            -limit
        } else {
            limit
        };
        let limit = limit.clamp(-90, 90);
        let primary = mods::state_prop(args.state, "axis") == Some("x");
        let changed = {
            let mut data = sensor.lock();
            let slot = if primary {
                &mut data.primary
            } else {
                &mut data.secondary
            };
            let changed = *slot != limit;
            *slot = limit;
            changed
        };
        if changed {
            feedback_sound(args.world, args.position);
            sync(args.world, args.position);
        }
    }
}

/// What the gimbal sensor remembers: the power it gives on each side, and
/// the angle at which its rings stop.
struct GimbalData {
    /// By [`BlockDirection::to_index`].
    powers: [u8; 6],
    /// `ScrollValue1`: where the ring along the block's axis stops, in degrees.
    primary: i32,
    /// `ScrollValue2`: where the ring across it stops.
    secondary: i32,
}

/// Simulated's `GimbalSensorBlockEntity`.
pub struct GimbalSensorBlockEntity {
    position: BlockPos,
    data: Mutex<GimbalData>,
}

impl GimbalSensorBlockEntity {
    /// A fresh sensor at `position`, as placing one leaves it.
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(GimbalData {
                powers: [0; 6],
                primary: 45,
                secondary: 45,
            }),
        }
    }

    /// The sensor behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> MutexGuard<'_, GimbalData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getPower`: the power given towards `side`.
    fn power(&self, side: BlockDirection) -> u8 {
        self.lock().powers[side.to_index() as usize]
    }

    /// `setPower`: the power the lean `angle` gives on `side`, by the ring
    /// that stops it; a side whose power changed is told, with the block
    /// beside it.
    fn set_power(&self, world: &Arc<World>, side: BlockDirection, angle: f64, block_axis: Axis) {
        let changed = {
            let mut data = self.lock();
            let limit = if side.to_axis() == block_axis {
                data.primary
            } else {
                data.secondary
            };
            let power = lean_power(angle, limit);
            std::mem::replace(&mut data.powers[side.to_index() as usize], power) != power
        };
        if changed {
            world.update_neighbors(&self.position, None);
            world.update_neighbors(&self.position.offset(side.to_offset()), None);
        }
    }
}

impl BlockEntity for GimbalSensorBlockEntity {
    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        let mut powers = NbtCompound::new();
        for side in BlockDirection::all() {
            powers.put_int(
                side_name(side),
                i32::from(data.powers[side.to_index() as usize]),
            );
        }
        nbt.put_compound("Powers", powers);
        nbt.put_int("ScrollValue1", data.primary);
        nbt.put_int("ScrollValue2", data.secondary);
    }

    /// `read`.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let sensor = Self::new(position);
        let mut data = sensor.lock();
        if let Some(powers) = nbt.get_compound("Powers") {
            for side in BlockDirection::all() {
                data.powers[side.to_index() as usize] =
                    powers.get_int(side_name(side)).unwrap_or(0).clamp(0, 15) as u8;
            }
        }
        data.primary = nbt.get_int("ScrollValue1").unwrap_or(45);
        data.secondary = nbt.get_int("ScrollValue2").unwrap_or(45);
        drop(data);
        sensor
    }

    /// `tick`: how far the sub-level leans, read on four sides; off any
    /// sub-level it keeps what it last read.
    fn tick(&self, world: &Arc<World>) {
        let Some(motion) = world.sublevel_motion(&self.position) else {
            return;
        };
        let block_axis = match mods::state_prop(world.get_block_state_id(&self.position), "axis") {
            Some("x") => Axis::X,
            _ => Axis::Z,
        };
        let (east, south) = lean(motion.orientation);
        self.set_power(world, BlockDirection::East, east, block_axis);
        self.set_power(world, BlockDirection::West, -east, block_axis);
        self.set_power(world, BlockDirection::South, south, block_axis);
        self.set_power(world, BlockDirection::North, -south, block_axis);
    }

    fn resource_location(&self) -> &'static str {
        GIMBAL
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `Direction.getName`, as the `Powers` tag names the sides.
const fn side_name(side: BlockDirection) -> &'static str {
    match side {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_altitude_sensor_spans_its_range_over_the_world() {
        // Over a world from -64 to 320, the default range 0 to 1 covers
        // it all: the bottom reads 0, the top 15, and the middle rounds.
        let (min, max) = (-64.0, 320.0);
        assert_eq!(altitude_signal(-64.0, min, max, 0.0, 1.0), 0);
        assert_eq!(altitude_signal(320.0, min, max, 0.0, 1.0), 15);
        assert_eq!(altitude_signal(128.0, min, max, 0.0, 1.0), 8);
        // A range from half way up to the top leaves the lower half at 0.
        assert_eq!(altitude_signal(0.0, min, max, 0.5, 1.0), 0);
        assert_eq!(altitude_signal(224.0, min, max, 0.5, 1.0), 8);
        // A range the wrong way round reads upside down; one left empty
        // reads full above it and nothing below.
        assert_eq!(altitude_signal(100.0, min, max, 1.0, 0.0), 9);
        assert_eq!(altitude_signal(224.0, min, max, 0.5, 0.5), 15);
        assert_eq!(altitude_signal(0.0, min, max, 0.5, 0.5), 0);
    }

    #[test]
    fn a_velocity_sensor_reads_the_speed_along_its_axis() {
        let east = Vector3::new(1.0, 0.0, 0.0);
        // A block a tick east of where it was goes 20 blocks a second.
        assert_eq!(velocity_strength(east, east, -10.0), (20.0, -15));
        assert_eq!(
            velocity_strength(Vector3::new(0.0, 0.5, 0.0), east, 10.0),
            (0.0, 0)
        );
        assert_eq!(velocity_strength(east * 0.25, east, 10.0), (5.0, 7));
        // Under a twentieth of a block a tick reads as still.
        assert_eq!(velocity_strength(east * 0.002, east, 10.0), (0.0, 0));
        assert_eq!(powered_of(-3), "1");
        assert_eq!(powered_of(3), "2");
        assert_eq!(powered_of(0), "0");
    }

    #[test]
    fn a_gimbal_sensor_reads_a_lean_on_its_sides() {
        // Level: no lean anywhere. Rolled a quarter turn about Z, the
        // world's down pulls the sub-level's west side, and the angle
        // counted towards the east is negative; pitched a quarter turn
        // about X, down pulls its south side, and that angle is positive.
        assert_eq!(lean([0.0, 0.0, 0.0, 1.0]), (0.0, 0.0));
        let quarter = std::f32::consts::FRAC_PI_2;
        let (east, south) = lean([0.0, 0.0, (quarter / 2.0).sin(), (quarter / 2.0).cos()]);
        assert!((east + f64::from(quarter)).abs() < 1.0e-6, "{east}");
        assert_eq!(south, 0.0);
        let (east, south) = lean([(quarter / 2.0).sin(), 0.0, 0.0, (quarter / 2.0).cos()]);
        assert_eq!(east, 0.0);
        assert!((south - f64::from(quarter)).abs() < 1.0e-6, "{south}");
        // A ring stopping at 45 degrees reads half way at half its lean,
        // and full at and past its stop; one stopping at 0 reads nothing.
        assert_eq!(lean_power(0.0, 45), 0);
        assert_eq!(lean_power(f64::from(quarter) / 4.0, 45), 7);
        assert_eq!(lean_power(f64::from(quarter), 45), 15);
        assert_eq!(lean_power(-0.3, 45), 0);
        assert_eq!(lean_power(f64::from(quarter), 0), 0);
    }
}
