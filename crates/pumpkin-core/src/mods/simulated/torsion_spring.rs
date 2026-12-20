//! Simulated's torsion spring: a kinetic block turned from behind whose
//! output shaft turns a set angle ahead of it and holds it while powered.
//!
//! The back is the block's own kinetic cell; the output shaft is a second
//! cell at the same place, keyed as `extra_position`, which is a generator
//! that turns while the spring winds, and winds back when the block is no
//! longer powered. Comparators read the angle on the two horizontal sides,
//! by the way the spring faces.
//! Ported from `S:content.blocks.torsion_spring` (Create: Aeronautics'
//! Simulated, MIT licensed) on Create's `ExtraKinetics`. `S:` is
//! `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::{BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    PlacedArgs, SetValueSettingsArgs,
};
use crate::mods::create::decoration::{bool_str, facing_of, flag, set_flag, set_props};
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequenceContext, SequencerInstructions, rotation,
};
use crate::mods::create::value_settings::feedback_sound;
use crate::world::World;

/// The block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:torsion_spring";

/// `getExtraKineticsSaveName`: the output cell's tag within the block's.
const OUTPUT_TAG: &str = "TorsionSpringOutput";

/// `TorsionSpringScrollValueBehaviour.between`: the angle the output turns
/// for a turn of the back, in degrees.
const ANGLE_MIN: i32 = 1;
/// `TorsionSpringScrollValueBehaviour.setValue`.
const DEFAULT_ANGLE: i32 = 90;

/// `CKinetics.kineticValidationFrequency`: how often the output checks its
/// source, which it does its own way.
const VALIDATION_FREQUENCY: i32 = 60;

/// `getAnalogOutputSignalFrom`: an angle this small counts as none.
const ANALOG_EPSILON: f64 = 0.99;

/// A turn this short from the target counts as arrived, within the rounding
/// of the steps it was wound in.
const TURN_EPSILON: f64 = 1.0e-6;

/// What the spring's back remembers.
struct SpringData {
    /// `ScrollValueBehaviour`: the angle input.
    angle_input: i32,
    /// `sequencedAngleLimit`: the angle a sequenced gearshift up the line
    /// allows, or none.
    sequenced_angle_limit: f64,
}

/// Simulated's `TorsionSpringBlockEntity`: the spring's back.
pub struct TorsionSpringBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<SpringData>,
    /// `springOutput`.
    output: Arc<TorsionOutput>,
}

impl TorsionSpringBlockEntity {
    /// A fresh spring at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(SpringData {
                angle_input: DEFAULT_ANGLE,
                sequenced_angle_limit: -1.0,
            }),
            output: Arc::new(TorsionOutput::new(kinetics::extra_position(&position))),
        }
    }

    pub(in crate::mods::simulated) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let spring = Self::new(position);
        let mut data = spring.lock();
        data.angle_input = nbt.get_int("Value").unwrap_or(DEFAULT_ANGLE);
        data.sequenced_angle_limit = sequenced_angle_limit_of(nbt);
        drop(data);
        *spring.lock_kinetic() = kinetics::read_nbt(nbt);
        if let Some(output) = nbt.get_compound(OUTPUT_TAG) {
            spring.output.read(output);
        }
        spring
    }

    fn lock(&self) -> MutexGuard<'_, SpringData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The output, as the pass and the propagator see it.
    fn output_entity(&self) -> Arc<dyn BlockEntity> {
        Arc::clone(&self.output) as Arc<dyn BlockEntity>
    }

    /// `ScrollValueBehaviour.setValue`.
    fn set_angle_input(&self, world: &Arc<World>, value: i32) {
        let changed = self.lock().angle_input != value;
        self.lock().angle_input = value;
        if changed {
            feedback_sound(world, &self.position);
            self.sync(world);
        }
    }

    /// `sendData`: the block's entity, which carries the output's tag.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `tick`: the output first, then the pass looks at the back.
    fn tick(&self, world: &Arc<World>) {
        if let Some(me) = spring_at(world, &self.position) {
            me.output.tick(world, &me);
        }
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }
}

/// `SequencedAngleLimit`, absent or negative for none.
fn sequenced_angle_limit_of(nbt: &NbtCompound) -> f64 {
    nbt.get_double("SequencedAngleLimit")
        .filter(|limit| *limit >= 0.0)
        .unwrap_or(-1.0)
}

impl KineticEntity for TorsionSpringBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn extra_kinetics(&self) -> Option<Arc<dyn BlockEntity>> {
        Some(self.output_entity())
    }

    /// `onSpeedChanged`: the angle a sequencer allows is taken again, and
    /// the output learns the last speed the back turned at.
    fn speed_changed(&self, _world: &Arc<World>, previous: f32) {
        let speed = self.lock_kinetic().speed;
        let sequence = self.lock_kinetic().sequence;
        self.lock().sequenced_angle_limit = match sequence {
            Some(context) if context.instruction == SequencerInstructions::TurnAngle => {
                context.effective_value(speed)
            }
            _ => -1.0,
        };
        self.output.parent_speed_changed(previous, speed);
    }

    /// `calculateAddedStressCapacity`.
    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
}

impl BlockEntity for TorsionSpringBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    /// `write`: the back, then the output under its own name.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_int("Value", data.angle_input);
        if data.sequenced_angle_limit >= 0.0 {
            nbt.put_double("SequencedAngleLimit", data.sequenced_angle_limit);
        }
        drop(data);
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
        let mut output = NbtCompound::new();
        self.output.write(&mut output);
        nbt.put_compound(OUTPUT_TAG, output);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `remove`: the output leaves its network with the back.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        kinetics::removed(world, &self.output_entity());
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn spring_at(world: &World, position: &BlockPos) -> Option<Arc<TorsionSpringBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// `TorsionSpringBlockEntity.Output.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Stopped,
    Turning,
}

impl State {
    const fn from_ordinal(ordinal: i32) -> Self {
        match ordinal {
            1 => Self::Turning,
            _ => Self::Stopped,
        }
    }

    const fn ordinal(self) -> i32 {
        match self {
            Self::Stopped => 0,
            Self::Turning => 1,
        }
    }
}

/// What the output remembers besides its kinetics.
struct OutputData {
    old_angle: f64,
    angle: f64,
    rotation_duration_ticks: i32,
    rotation_progress_ticks: i32,
    sequenced_angle_limit: f64,
    /// `lastSpringSpeed`: the last speed the back turned at, not zero.
    last_spring_speed: f32,
    generated_speed: f32,
    target_angle: f64,
    state: State,
    queued_speed: f32,
    validation_countdown: i32,
}

/// Simulated's `TorsionSpringBlockEntity.Output`: the spring's output
/// shaft, a generator that turns while the spring winds.
///
/// It is the block's second kinetic cell, at `extra_position`, and never a
/// block entity in the world.
pub struct TorsionOutput {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<OutputData>,
    /// `reActivateSource`.
    re_activate: AtomicBool,
}

impl TorsionOutput {
    fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(OutputData {
                old_angle: 0.0,
                angle: 0.0,
                rotation_duration_ticks: 0,
                rotation_progress_ticks: 0,
                sequenced_angle_limit: -1.0,
                last_spring_speed: 0.0,
                generated_speed: 0.0,
                target_angle: 0.0,
                state: State::Stopped,
                queued_speed: 0.0,
                validation_countdown: 0,
            }),
            re_activate: AtomicBool::new(false),
        }
    }

    fn read(&self, nbt: &NbtCompound) {
        *self.lock_kinetic() = kinetics::read_nbt(nbt);
        let mut data = self.lock();
        data.old_angle = nbt.get_double("OldAngle").unwrap_or(0.0);
        data.angle = nbt.get_double("Angle").unwrap_or(0.0);
        data.target_angle = nbt.get_double("TargetAngle").unwrap_or(0.0);
        data.last_spring_speed = nbt.get_float("LastSpringSpeed").unwrap_or(0.0);
        data.sequenced_angle_limit = sequenced_angle_limit_of(nbt);
        data.rotation_progress_ticks = nbt.get_int("RotationProgressTicks").unwrap_or(0);
        data.rotation_duration_ticks = nbt.get_int("RotationDurationTicks").unwrap_or(0);
        data.generated_speed = nbt.get_float("GeneratedSpeed").unwrap_or(0.0);
        data.queued_speed = nbt.get_float("QueuedSpeed").unwrap_or(0.0);
        data.state = State::from_ordinal(nbt.get_int("CurrentState").unwrap_or(0));
    }

    fn write(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
        let data = self.lock();
        nbt.put_double("OldAngle", data.old_angle);
        nbt.put_double("Angle", data.angle);
        nbt.put_double("TargetAngle", data.target_angle);
        nbt.put_float("LastSpringSpeed", data.last_spring_speed);
        nbt.put_int("CurrentState", data.state.ordinal());
        nbt.put_int("RotationProgressTicks", data.rotation_progress_ticks);
        nbt.put_int("RotationDurationTicks", data.rotation_duration_ticks);
        nbt.put_float("GeneratedSpeed", data.generated_speed);
        nbt.put_float("QueuedSpeed", data.queued_speed);
        if data.sequenced_angle_limit >= 0.0 {
            nbt.put_double("SequencedAngleLimit", data.sequenced_angle_limit);
        }
    }

    fn lock(&self) -> MutexGuard<'_, OutputData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getAngle`.
    fn angle(&self) -> f64 {
        self.lock().angle
    }

    /// `updateParentSpeed`.
    fn parent_speed_changed(&self, previous: f32, new_parent_speed: f32) {
        let kept = if new_parent_speed != 0.0 {
            new_parent_speed
        } else if previous != 0.0 {
            previous
        } else {
            return;
        };
        self.lock().last_spring_speed = kept;
    }

    /// `Output.tick`: the pass's part for a generator, the winding of the
    /// angle, and whether to start, keep or undo it.
    fn tick(self: &Arc<Self>, world: &Arc<World>, spring: &Arc<TorsionSpringBlockEntity>) {
        // The built-in validation would stop a generator whose speed is set
        // while its generated speed is still zero: it is switched off, and
        // `customValidateKinetics` run in its place.
        self.lock_kinetic().validation_countdown = i32::MAX;
        let validate = {
            let mut data = self.lock();
            data.validation_countdown -= 1;
            if data.validation_countdown <= 0 {
                data.validation_countdown = VALIDATION_FREQUENCY;
                true
            } else {
                false
            }
        };
        if validate {
            self.custom_validate(world);
        }
        let queued = self.lock().queued_speed;
        self.lock().generated_speed = queued;
        // The pass takes the reactivation itself and makes the speed then.
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), reactivated) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let parent_position = spring.position;
        self.lock().old_angle = self.angle();
        let angular_speed = f64::from(kinetics::convert_to_angular(kinetics::cell_speed(
            &self.kinetic,
        )));
        // Block entities tick in parallel, and a comparator reading the
        // angle locks it too: the neighbours are told after the lock is gone.
        let mut wound = false;
        {
            let mut data = self.lock();
            // `rotationProgressTicks` counts up to the duration, then resets.
            if data.rotation_duration_ticks >= 0
                && data.rotation_progress_ticks >= 0
                && data.rotation_progress_ticks <= data.rotation_duration_ticks
            {
                data.rotation_progress_ticks += 1;
                let step = if data.sequenced_angle_limit >= 0.0 {
                    angular_speed.clamp(-data.sequenced_angle_limit, data.sequenced_angle_limit)
                } else {
                    angular_speed
                };
                if data.sequenced_angle_limit >= 0.0 {
                    data.sequenced_angle_limit = (data.sequenced_angle_limit - step.abs()).max(0.0);
                }
                data.angle += step;
                wound = true;
                if data.rotation_progress_ticks == data.rotation_duration_ticks {
                    data.rotation_progress_ticks = -1;
                    data.rotation_duration_ticks = -1;
                    // The pass reads the reactivation before the next tick copies the queued speed over.
                    data.queued_speed = 0.0;
                    data.generated_speed = 0.0;
                    data.state = State::Stopped;
                    drop(data);
                    let mut kinetic = self.lock_kinetic();
                    kinetic.sequence = None;
                    kinetic.update_speed = true;
                    drop(kinetic);
                    self.re_activate.store(true, Ordering::Relaxed);
                }
            }
        }
        if wound {
            world.update_neighbors(&parent_position, None);
        }
        let powered = flag(world.get_block_state_id(&parent_position), "powered");
        let parent_stopped = kinetics::cell_speed(&spring.kinetic) == 0.0;
        let (state, target_angle, generated) = {
            let data = self.lock();
            (data.state, data.target_angle, data.generated_speed)
        };
        let target = f64::from(spring.lock().angle_input)
            * f64::from(kinetics::cell_speed(&spring.kinetic).signum());
        match state {
            State::Turning if parent_stopped => {
                if target_angle != 0.0 || powered {
                    self.stop_turning();
                }
            }
            State::Stopped if parent_stopped && !powered => {
                if target_angle != 0.0 {
                    self.begin_turn_to(world, 0.0);
                }
            }
            State::Turning => {
                // A change of the back's target or speed starts the turn
                // anew next tick.
                if target_angle != target || self.last_spring_speed() != generated {
                    self.stop_turning();
                }
            }
            State::Stopped => self.begin_turn_to(world, target),
        }
    }

    fn last_spring_speed(&self) -> f32 {
        self.lock().last_spring_speed
    }

    /// `customValidateKinetics`: a source that has stopped turning is let
    /// go of.
    fn custom_validate(&self, world: &Arc<World>) {
        let source = self.lock_kinetic().source;
        let Some(source) = source else {
            return;
        };
        let me = self.entity_self(world);
        if self.lock_kinetic().network.is_none() {
            if let Some(me) = me {
                kinetics::remove_source(world, &me);
            }
            return;
        }
        if !world
            .level
            .is_chunk_loaded(&kinetics::plain_position(&source).chunk_position())
        {
            return;
        }
        let turned = kinetics::at(world, &source).is_some_and(|source| {
            kinetics::theoretical_speed(&source).is_some_and(|speed| speed != 0.0)
        });
        if !turned && let Some(me) = me {
            kinetics::remove_source(world, &me);
            kinetics::detach(world, &self.position);
        }
    }

    /// The output as `Arc<dyn BlockEntity>`: the spring at its place has it.
    fn entity_self(&self, world: &Arc<World>) -> Option<Arc<dyn BlockEntity>> {
        spring_at(world, &kinetics::plain_position(&self.position))
            .map(|spring| spring.output_entity())
    }

    /// `stopTurning`.
    fn stop_turning(&self) {
        let mut data = self.lock();
        data.rotation_progress_ticks = -1;
        data.rotation_duration_ticks = -1;
        data.sequenced_angle_limit = -1.0;
        data.target_angle = f64::MAX;
        data.queued_speed = 0.0;
        data.generated_speed = 0.0;
        data.state = State::Stopped;
        drop(data);
        let mut kinetic = self.lock_kinetic();
        kinetic.sequence = None;
        kinetic.update_speed = true;
        drop(kinetic);
        self.re_activate.store(true, Ordering::Relaxed);
    }

    /// `beginTurnTo`: the output turns the back's angle input towards
    /// `target`, at the speed the back last turned.
    fn begin_turn_to(&self, world: &Arc<World>, target: f64) {
        let mut relative = target - self.angle();
        // A turn ends within rounding of its target: that counts as there,
        // or each tick would start a turn of a hair's width.
        if relative.abs() < TURN_EPSILON {
            self.lock().angle = target;
            return;
        }
        let (state, current_target) = {
            let data = self.lock();
            (data.state, data.target_angle)
        };
        if state == State::Turning && current_target == target {
            return;
        }
        let last_speed = (self.last_spring_speed().abs() as f64 * relative.signum()) as f32;
        if let Some(spring) = spring_at(world, &kinetics::plain_position(&self.position)) {
            let parent_limit = spring.lock().sequenced_angle_limit;
            if parent_limit >= 0.0 {
                relative = relative.clamp(-parent_limit, parent_limit);
            }
            let me = spring.output_entity();
            kinetics::detach(world, &me.get_position());
        }
        let degrees_per_tick = f64::from(kinetics::convert_to_angular(last_speed.abs()));
        let sequence = SequenceContext {
            instruction: SequencerInstructions::TurnAngle,
            relative_value: if last_speed == 0.0 {
                0.0
            } else {
                relative / f64::from(last_speed)
            },
        };
        let mut data = self.lock();
        data.last_spring_speed = last_speed;
        data.target_angle = target;
        data.rotation_duration_ticks = (relative.abs() / degrees_per_tick).ceil() as i32 + 2;
        data.rotation_progress_ticks = 0;
        data.sequenced_angle_limit = sequence.effective_value(last_speed);
        data.state = State::Turning;
        data.queued_speed = last_speed;
        data.generated_speed = last_speed;
        drop(data);
        let mut kinetic = self.lock_kinetic();
        kinetic.sequence = Some(sequence);
        kinetic.update_speed = true;
        drop(kinetic);
        self.re_activate.store(true, Ordering::Relaxed);
    }
}

impl KineticEntity for TorsionOutput {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `getGeneratedSpeed`.
    fn generated_speed(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        self.lock().generated_speed
    }

    fn is_generator(&self) -> bool {
        true
    }

    /// `calculateStressApplied` and `calculateAddedStressCapacity`: the
    /// output neither costs nor adds anything.
    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }

    /// `ExtraKineticsBlockEntity`: the output's own shaft, ahead of the
    /// spring.
    fn cell_rotation(&self, state: BlockStateId) -> Option<rotation::Rotation> {
        Some(rotation::Rotation {
            axis: facing_of(state)?.to_axis(),
            shafts: rotation::Shafts::Towards,
            cog: rotation::Cog::None,
        })
    }

    /// `copySequenceContextFrom`: the output keeps the turn it set itself.
    fn copies_sequence(&self) -> bool {
        false
    }
}

impl BlockEntity for TorsionOutput {
    /// The back ticks the output; the pass never finds it on its own.
    fn tick(&self, _world: &Arc<World>) {}

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let output = Self::new(position);
        output.read(nbt);
        output
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `TorsionSpringBlock`.
pub struct TorsionSpringBlock;

impl BlockMetadata for TorsionSpringBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[ENTITY])
    }
}

impl BlockBehaviour for TorsionSpringBlock {
    /// `getStateForPlacement`: as a `DirectionalKineticBlock`, powered as
    /// the neighbours have it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let state = kinetics::blocks::directional_kinetic_on(&args);
        let powered = crate::block::blocks::redstone::block_receives_redstone_power(
            args.world,
            args.position,
        );
        set_props(args.block, state, &[("powered", bool_str(powered))])
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `neighborChanged`: `POWERED` follows the signal.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let signal = crate::block::blocks::redstone::block_receives_redstone_power(
            args.world,
            args.position,
        );
        if signal != flag(state, "powered")
            && let Some(next) = set_flag(args.block, state, "powered", signal)
        {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        }
    }

    /// `ScrollValueBehaviour.setValue`: the angle input, 1 to 360 degrees.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(spring) = spring_at(args.world, args.position) else {
            return;
        };
        spring.set_angle_input(args.world, args.settings.value.max(ANGLE_MIN));
    }

    /// `getAnalogOutputSignalFrom`: the angle by the angle input, on the
    /// side a comparator faces clockwise of the spring's facing for a
    /// positive angle, counter-clockwise for a negative one.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let Some(spring) = spring_at(args.world, args.position) else {
            return Some(0);
        };
        let Some(facing) = facing_of(args.state.id) else {
            return Some(0);
        };
        let angle = spring.output.angle();
        let angle_input = spring.lock().angle_input;
        if angle.abs() < ANALOG_EPSILON {
            return Some(0);
        }
        let frac = (angle / f64::from(angle_input)).clamp(-1.0, 1.0);
        let sign = if matches!(facing, BlockDirection::East | BlockDirection::South) {
            -1.0
        } else {
            1.0
        };
        let scaled = if frac < 0.0 {
            (frac * 15.0).floor()
        } else {
            (frac * 15.0).ceil()
        } * sign;
        let value = scaled as i32;
        // The comparator's facing is the opposite of the face of the
        // spring it reads.
        let dir = args.direction.opposite();
        let clockwise = facing.clockwise_around(Axis::Y);
        let counter_clockwise = clockwise
            .clockwise_around(Axis::Y)
            .clockwise_around(Axis::Y);
        if clockwise == dir && value > 0 {
            Some(u8::try_from(value).unwrap_or(15))
        } else if counter_clockwise == dir && value < 0 {
            Some(u8::try_from(-value).unwrap_or(15))
        } else {
            Some(0)
        }
    }
}
