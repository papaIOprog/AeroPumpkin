//! Create's clockwork bearing.
//!
//! Two contraptions in a row before it turn as the hands of a clock: the
//! first run of blocks along the way it faces is the hour hand, the run
//! after it the minute hand, each at the angle the world's time says, at the
//! speed its network turns. `C:` is `com.simibubi.create.content.contraptions.bearing`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::BlockDirection;
use pumpkin_data::block_properties::Axis;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashSet;

use super::entity::{ClockHand, ControlledContraptionEntity};
use super::facing_of;
use super::gather;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::world::World;

/// The block entity type of the clockwork bearing, as the clients name it.
pub const CLOCKWORK_BEARING: &str = "create:clockwork_bearing";
/// `getLazyTickRate`: every so many ticks the clients hear the hands' angles.
const SYNC_TICKS: u32 = 3;
/// How far along its facing the bearing looks for the hour hand's end:
/// `assembleClockworkAt`'s loop.
const MAX_HAND_LENGTH: i32 = 16;
/// Ticks in a Minecraft day.
const DAY: i64 = 24000;
/// Ticks in a Minecraft hour.
const HOUR: i64 = 1000;

/// `ClockworkBearingBlockEntity.ClockHands`, as the scroll option's index:
/// which hand the first run of blocks is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ClockHands {
    #[default]
    HourFirst,
    MinuteFirst,
    HourFirst24,
}

impl ClockHands {
    const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::MinuteFirst,
            2 => Self::HourFirst24,
            _ => Self::HourFirst,
        }
    }

    const fn index(self) -> i32 {
        match self {
            Self::HourFirst => 0,
            Self::MinuteFirst => 1,
            Self::HourFirst24 => 2,
        }
    }
}

/// `AngleHelper.getShortestAngleDiff`: `current` to `target`, within -180..180.
fn shortest_angle_diff(current: f32, target: f32) -> f32 {
    let diff = (target - current) % 360.0;
    if diff > 180.0 {
        diff - 360.0
    } else if diff < -180.0 {
        diff + 360.0
    } else {
        diff
    }
}

/// Create's `ClockworkBearingBlockEntity`.
pub struct ClockworkBearingBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    hour_angle: Mutex<f32>,
    minute_angle: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    mode: Mutex<ClockHands>,
    /// `hourHand` and `minuteHand`: the `create:stationary_contraption` of
    /// each hand while running.
    hour_hand: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    minute_hand: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    /// `lastException`, as its message.
    last_exception: Mutex<Option<String>>,
    sync_countdown: Mutex<u32>,
}

impl ClockworkBearingBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            hour_angle: Mutex::new(0.0),
            minute_angle: Mutex::new(0.0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            mode: Mutex::new(ClockHands::HourFirst),
            hour_hand: Mutex::new(None),
            minute_hand: Mutex::new(None),
            last_exception: Mutex::new(None),
            sync_countdown: Mutex::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let bearing = Self::new(position);
        *bearing
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        *bearing
            .hour_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("HourAngle").unwrap_or(0.0);
        *bearing
            .minute_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("MinuteAngle").unwrap_or(0.0);
        // A running clock waits for its hands, entities that are loaded with
        // their chunk and find the clockwork again.
        bearing
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        *bearing
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            ClockHands::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
        *bearing
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        bearing
    }

    /// `attach`: a hand that found its clockwork again is held and turned
    /// from here on.
    fn attach(&self, world: &Arc<World>, contraption: &Arc<ControlledContraptionEntity>) {
        let super::entity::ContraptionKind::Clockwork { hand, offset } = contraption.kind() else {
            return;
        };
        let Some(facing) = self.facing(world) else {
            return;
        };
        let step = facing.to_offset();
        let steps = offset + 1;
        let anchor = BlockPos(
            self.position.0 + Vector3::new(step.x * steps, step.y * steps, step.z * steps),
        );
        self.set_hand(hand, Some(Arc::clone(contraption)));
        contraption.set_position(anchor.0.to_f64());
        self.running.store(true, Ordering::Relaxed);
        self.tell(world);
    }

    fn hand(&self, hand: ClockHand) -> Option<Arc<ControlledContraptionEntity>> {
        let held = match hand {
            ClockHand::Hour => &self.hour_hand,
            ClockHand::Minute => &self.minute_hand,
        };
        held.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_hand(&self, hand: ClockHand, contraption: Option<Arc<ControlledContraptionEntity>>) {
        let held = match hand {
            ClockHand::Hour => &self.hour_hand,
            ClockHand::Minute => &self.minute_hand,
        };
        *held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = contraption;
    }

    /// `isRunning`.
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn facing(&self, world: &Arc<World>) -> Option<BlockDirection> {
        facing_of(world.get_block_state_id(&self.position))
    }

    /// `getAngularSpeed`: the speed the hands turn at, in degrees per tick,
    /// always clockwise.
    fn angular_speed(&self, world: &Arc<World>) -> f32 {
        let speed = kinetics::data_at(world, &self.position).map_or(0.0, |data| {
            if data.over_stressed { 0.0 } else { data.speed }
        });
        -(speed.abs() * 3.0 / 10.0)
    }

    /// `getHourTarget`: the angle the hour hand points at, in degrees.
    fn hour_target(&self, world: &Arc<World>, cycle24: bool) -> f32 {
        let day_time = day_time(world);
        let hours = (day_time / HOUR as i32 + 6) % 24;
        let Some(facing) = self.facing(world) else {
            return 0.0;
        };
        let step = axis_step(facing);
        let cycle = if cycle24 { 24 } else { 12 };
        -(step * 360) as f32 / cycle as f32 * (hours % cycle) as f32
    }

    /// `getMinuteTarget`: the angle the minute hand points at, in degrees.
    fn minute_target(&self, world: &Arc<World>) -> f32 {
        let day_time = day_time(world);
        let minutes = day_time % HOUR as i32 * 60 / HOUR as i32;
        let Some(facing) = self.facing(world) else {
            return 0.0;
        };
        -(axis_step(facing) * 360) as f32 / 60.0 * minutes as f32
    }

    /// `getHourArmSpeed`: towards the hour target, no faster than the
    /// network turns.
    fn hour_speed(&self, world: &Arc<World>) -> f32 {
        let speed = self.angular_speed(world);
        if speed == 0.0 {
            return 0.0;
        }
        let mode = *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = match mode {
            ClockHands::HourFirst => self.hour_target(world, false),
            ClockHands::MinuteFirst => self.minute_target(world),
            ClockHands::HourFirst24 => self.hour_target(world, true),
        };
        let diff = shortest_angle_diff(
            *self
                .hour_angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            target,
        );
        if diff < 0.0 {
            speed.max(diff)
        } else {
            (-speed).min(diff)
        }
    }

    /// `getMinuteArmSpeed`.
    fn minute_speed(&self, world: &Arc<World>) -> f32 {
        let speed = self.angular_speed(world);
        if speed == 0.0 {
            return 0.0;
        }
        let mode = *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = match mode {
            ClockHands::MinuteFirst => self.hour_target(world, false),
            ClockHands::HourFirst | ClockHands::HourFirst24 => self.minute_target(world),
        };
        let diff = shortest_angle_diff(
            *self
                .minute_angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            target,
        );
        if diff < 0.0 {
            speed.max(diff)
        } else {
            (-speed).min(diff)
        }
    }

    /// `applyRotations`.
    fn apply_rotations(&self, world: &Arc<World>) {
        let axis = self
            .facing(world)
            .map_or(Axis::X, |facing| facing.to_axis());
        let hour_angle = *self
            .hour_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let minute_angle = *self
            .minute_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hour) = self.hand(ClockHand::Hour) {
            hour.set_angle(hour_angle);
            hour.set_rotation_axis(axis);
        }
        if let Some(minute) = self.hand(ClockHand::Minute) {
            minute.set_angle(minute_angle);
            minute.set_rotation_axis(axis);
        }
    }

    /// `assemble` with `ClockworkContraption.assembleClockworkAt`: the hour
    /// hand is the first run of blocks along the facing, the minute hand the
    /// run after it.
    fn assemble(&self, world: &Arc<World>) {
        let Some(facing) = self.facing(world) else {
            return;
        };
        let offset = facing.to_offset();
        // `Contraption.assemble` searches from the block in front; the hour
        // hand's anchor is the first block, the minute hand's the one past
        // the hour hand's last.
        let hour_anchor = self.position.offset(offset);
        let hour = match gather::search(world, hour_anchor.0, self.position.0) {
            Ok(Some(gathered)) => gathered,
            Ok(None) => {
                self.tell(world);
                return;
            }
            Err(message) => {
                self.failed(world, Some(message));
                return;
            }
        };
        let hour_entity = match ControlledContraptionEntity::assemble_kind(
            world,
            self.position,
            hour_anchor,
            facing,
            &hour,
            0,
            super::entity::ContraptionKind::Clockwork {
                hand: ClockHand::Hour,
                offset: 0,
            },
        ) {
            Ok(Some(entity)) => entity,
            Ok(None) => {
                self.tell(world);
                return;
            }
            Err(message) => {
                self.failed(world, Some(message));
                return;
            }
        };
        let minute = match self.assemble_minute_hand(world, facing, &hour) {
            Ok(minute) => minute,
            Err(message) => {
                hour_entity.disassemble(world);
                self.failed(world, Some(message));
                return;
            }
        };
        self.set_hand(ClockHand::Hour, Some(hour_entity));
        self.set_hand(ClockHand::Minute, minute);
        *self
            .hour_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        *self
            .minute_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        self.running.store(true, Ordering::Relaxed);
        // Clear any old exception and broadcast the fresh `Running: true` state.
        self.failed(world, None);
    }

    /// The minute hand: `ClockworkContraption.assembleClockworkAt`, which
    /// looks for the run of blocks starting right behind the hour hand's
    /// last, leaving the hour hand's blocks where they are. `None` without any.
    fn assemble_minute_hand(
        &self,
        world: &Arc<World>,
        facing: BlockDirection,
        hour: &gather::Gathered,
    ) -> Result<Option<Arc<ControlledContraptionEntity>>, String> {
        // How long the hour hand is: the first of the 16 blocks along the
        // facing, counted from its anchor, that is not one of its blocks.
        let offset = facing.to_offset();
        let hour_blocks: FxHashSet<Vector3<i32>> = hour.blocks.iter().copied().collect();
        let mut hour_length = 0;
        for i in 0..MAX_HAND_LENGTH {
            let along = self.position.0 + offset * (i + 1);
            if !hour_blocks.contains(&along) {
                hour_length = i;
                break;
            }
        }
        if hour_length == 0 {
            return Ok(None);
        }
        // The minute hand's anchor is `offset` blocks further along than the
        // hour hand's.
        let minute_anchor = self.position.0 + offset * (hour_length + 1);
        let minute = gather::search_ignoring(world, minute_anchor, self.position.0, &hour_blocks)?
            .filter(|minute| !minute.blocks.is_empty());
        let Some(minute) = minute else {
            return Ok(None);
        };
        ControlledContraptionEntity::assemble_kind(
            world,
            self.position,
            BlockPos(minute_anchor),
            facing,
            &minute,
            0,
            super::entity::ContraptionKind::Clockwork {
                hand: ClockHand::Minute,
                offset: hour_length,
            },
        )
    }

    /// `sendData` after an assembly that came to `exception`: the clients
    /// hear of it, and show it.
    fn failed(&self, world: &Arc<World>, exception: Option<String>) {
        *self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = exception;
        self.tell(world);
    }

    /// `disassemble`: both hands are placed where they stand.
    fn disassemble(&self, world: &Arc<World>) {
        if !self.running()
            && self.hand(ClockHand::Hour).is_none()
            && self.hand(ClockHand::Minute).is_none()
        {
            return;
        }
        *self
            .hour_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        *self
            .minute_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        self.apply_rotations(world);
        for hand in [ClockHand::Hour, ClockHand::Minute] {
            if let Some(contraption) = self.hand(hand) {
                contraption.disassemble(world);
            }
            self.set_hand(hand, None);
        }
        self.running.store(false, Ordering::Relaxed);
        self.tell(world);
    }

    /// `sendData`: the clients hear the bearing's state.
    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

/// The world's time of day, in ticks: `Level.getDayTime` for a natural
/// dimension, the overworld's day.
fn day_time(world: &World) -> i32 {
    let time = world
        .level_time
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    i32::try_from(time.time_of_day % DAY).unwrap_or(i32::MAX)
}

/// The sign of `facing` along its axis: `Direction.AxisDirection.getStep`.
fn axis_step(direction: BlockDirection) -> i32 {
    direction.to_offset().x + direction.to_offset().y + direction.to_offset().z
}

/// `angle = (angle + speed) % 360`, under the angle's lock.
fn advance(angle: &Mutex<f32>, speed: f32) {
    let mut angle = angle
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *angle = (*angle + speed) % 360.0;
}

/// `ClockworkBearingBlockEntity.isAttachedTo`.
pub(super) fn holds(entity: &dyn BlockEntity, contraption: &ControlledContraptionEntity) -> bool {
    let Some(bearing) = entity
        .as_any()
        .downcast_ref::<ClockworkBearingBlockEntity>()
    else {
        return false;
    };
    [ClockHand::Hour, ClockHand::Minute]
        .into_iter()
        .any(|hand| {
            bearing.hand(hand).is_some_and(|held| {
                std::ptr::eq(Arc::as_ptr(&held), std::ptr::from_ref(contraption))
            })
        })
}

/// `IControlContraption`: a clockwork bearing.
pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<ClockworkBearingBlockEntity>()
        .is_some()
}

/// `IControlContraption.attach` for a clockwork bearing's block entity.
pub(super) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<ControlledContraptionEntity>,
) {
    if let Some(bearing) = entity
        .as_any()
        .downcast_ref::<ClockworkBearingBlockEntity>()
    {
        bearing.attach(world, contraption);
    }
}

impl KineticEntity for ClockworkBearingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `onSpeedChanged`: the hands assemble or disassemble next tick.
    fn speed_changed(&self, _world: &Arc<World>, _previous: f32) {
        self.assemble_next_tick.store(true, Ordering::Relaxed);
    }
}

impl BlockEntity for ClockworkBearingBlockEntity {
    /// `ClockworkBearingBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            if !self.running() {
                self.assemble(world);
                return;
            }
            // A running clock is taken down once its network stands still.
            let stopped = kinetics::data_at(world, &self.position)
                .is_none_or(|data| data.speed == 0.0 || data.over_stressed);
            let hands_gone = self.hand(ClockHand::Hour).is_none();
            if stopped && (hands_gone || self.running()) {
                for hand in [ClockHand::Hour, ClockHand::Minute] {
                    if let Some(contraption) = self.hand(hand) {
                        contraption.stop(world);
                    }
                }
                self.disassemble(world);
                return;
            }
        }
        if !self.running() {
            return;
        }
        for hand in [ClockHand::Hour, ClockHand::Minute] {
            if self
                .hand(hand)
                .is_some_and(|contraption| contraption.get_entity().is_removed())
            {
                self.set_hand(hand, None);
            }
        }
        // The speeds are worked out first: they read the kinetics, and no
        // angle lock is held across that.
        let hour_stalled = self
            .hand(ClockHand::Hour)
            .is_some_and(|hour| hour.is_stalled());
        let minute_stalled = self
            .hand(ClockHand::Minute)
            .is_some_and(|minute| minute.is_stalled());
        let hour_speed = if hour_stalled {
            0.0
        } else {
            self.hour_speed(world)
        };
        let minute_speed = if minute_stalled {
            0.0
        } else {
            self.minute_speed(world)
        };
        advance(&self.hour_angle, hour_speed);
        advance(&self.minute_angle, minute_speed);
        self.apply_rotations(world);
        // `lazyTick`: every 3 ticks clients hear the angles.
        let mut countdown = self
            .sync_countdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *countdown += 1;
        if *countdown >= SYNC_TICKS {
            *countdown = 0;
            drop(countdown);
            self.tell(world);
        }
    }

    /// `remove`: a bearing taken away places its hands immediately.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disassemble(world);
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    /// `write`: `Running`, `HourAngle`, `MinuteAngle` and the hands option,
    /// then the kinetics'.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Running", self.running());
        nbt.put_float(
            "HourAngle",
            *self
                .hour_angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        nbt.put_float(
            "MinuteAngle",
            *self
                .minute_angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        nbt.put_int(
            "ScrollValue",
            self.mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .index(),
        );
        let exc = self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        super::write_assembly_exception(nbt, exc.as_deref());
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        CLOCKWORK_BEARING
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl ClockworkBearingBlockEntity {
    fn lock_kinetic(&self) -> std::sync::MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn use_clockwork_with_item(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    let Some(entity) = args.world.get_block_entity(args.position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let Some(bearing) = entity
        .as_any()
        .downcast_ref::<ClockworkBearingBlockEntity>()
    else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if wrench::is_wrench(args.item_stack) {
        let result = wrench::use_on(args);
        if result == BlockActionResult::Success {
            bearing.disassemble(args.world);
        }
        return result;
    }
    if !args.player.may_build() || args.player.get_entity().is_sneaking() {
        return BlockActionResult::Fail;
    }
    if !args.item_stack.is_empty() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    if bearing.running() {
        bearing.disassemble(args.world);
    } else {
        bearing.assemble_next_tick.store(true, Ordering::Relaxed);
    }
    BlockActionResult::Success
}

fn set_clockwork_value(args: &SetValueSettingsArgs<'_>) {
    if args.behaviour != 0 {
        return;
    }
    let Some(entity) = args.world.get_block_entity(args.position) else {
        return;
    };
    let Some(bearing) = entity
        .as_any()
        .downcast_ref::<ClockworkBearingBlockEntity>()
    else {
        return;
    };
    *bearing
        .mode
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        ClockHands::from_index(args.settings.value);
    bearing.tell(args.world);
    feedback_sound(args.world, args.position);
}

/// Create's `ClockworkBearingBlock`.
pub struct ClockworkBearingBlock;

impl BlockMetadata for ClockworkBearingBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[CLOCKWORK_BEARING])
    }
}

impl BlockBehaviour for ClockworkBearingBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> pumpkin_data::BlockStateId {
        kinetics::blocks::directional_kinetic_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: an empty hand assembles or disassembles; anything else
    /// is the wrench's or nothing.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_clockwork_with_item(&args)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        set_clockwork_value(&args);
    }
}

#[cfg(test)]
mod tests {
    use super::{DAY, HOUR, shortest_angle_diff};

    #[test]
    fn the_shortest_difference_stays_within_half_a_turn() {
        assert_eq!(shortest_angle_diff(350.0, 10.0), 20.0);
        assert_eq!(shortest_angle_diff(10.0, 350.0), -20.0);
        assert!((shortest_angle_diff(0.0, 180.0) - 180.0).abs() < f32::EPSILON);
        assert_eq!(DAY, 24000);
        assert_eq!(HOUR, 1000);
    }
}
