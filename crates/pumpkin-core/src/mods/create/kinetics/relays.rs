//! Create's other relays and gauges, and the sequenced gearshift.
//!
//! The encased cogwheels, the chain drives and their adjustable gearshift,
//! the rotation speed controller, the speedometer and stressometer, and the
//! sequenced gearshift. `C:` is `com.simibubi.create.content.kinetics`.

use std::sync::{Arc, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, HorizontalFacingExt, mods,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CLevelEvent;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::blocks::{self, KineticBlockEntity, Relay};
use super::rotation::{self, ChainPart, Cog, chain_connection_axis, chain_part, rotation};
use super::{self as kinetics, MAX_ROTATION_SPEED, SequenceContext, SequencerInstructions};
use crate::block::blocks::redstone::{best_neighbor_signal, block_receives_redstone_power};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetComparatorOutputArgs,
    GetStateForNeighborUpdateArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs,
    PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, with};
use crate::world::World;

/// The block entity type of the encased cogwheel, as the clients name it.
pub const ENCASED_COGWHEEL: &str = "create:encased_cogwheel";
/// The same of the encased large cogwheel.
pub const ENCASED_LARGE_COGWHEEL: &str = "create:encased_large_cogwheel";
/// The same of the adjustable chain gearshift.
pub const ADJUSTABLE_CHAIN_GEARSHIFT: &str = "create:adjustable_chain_gearshift";
/// The same of the rotation speed controller.
pub const ROTATION_SPEED_CONTROLLER: &str = "create:rotation_speed_controller";
/// The same of the speedometer.
pub const SPEEDOMETER: &str = "create:speedometer";
/// The same of the stressometer.
pub const STRESSOMETER: &str = "create:stressometer";
/// The same of the sequenced gearshift.
pub const SEQUENCED_GEARSHIFT: &str = "create:sequenced_gearshift";

/// Create's `AllPackets.CONFIGURE_SEQUENCER` (C2S): the programme the
/// player set on a sequenced gearshift.
pub const CONFIGURE_SEQUENCER: &str = "create:configure_sequencer";

/// `CKinetics.mediumSpeed`.
const MEDIUM_SPEED: f32 = 30.0;
/// `CKinetics.fastSpeed`.
const FAST_SPEED: f32 = 100.0;
/// `ChainGearshiftBlockEntity.setLazyTickRate`.
const CHAIN_GEARSHIFT_LAZY_RATE: i32 = 40;
/// `SpeedControllerBlockEntity.DEFAULT_SPEED`.
const DEFAULT_CONTROLLER_SPEED: i32 = 16;
/// `LevelEvent.PARTICLES_DESTROY_BLOCK`.
const PARTICLES_DESTROY_BLOCK: i32 = 2001;
/// `BlockEntityConfigurationPacket.maxRange`.
const CONFIGURE_REACH: f64 = 20.0;

/// What the relays with a setting or a programme keep besides their
/// kinetics: the fields of Create's `ChainGearshiftBlockEntity`,
/// `SpeedControllerBlockEntity`, `GaugeBlockEntity` and
/// `SequencedGearshiftBlockEntity`.
#[derive(Debug, Clone)]
pub(super) struct Extra {
    /// `ChainGearshiftBlockEntity.signal`, and whether it changed since the
    /// block last looked (`signalChanged`).
    signal: i32,
    signal_changed: bool,
    /// Ticks left to the block's next `lazyTick`.
    lazy_countdown: i32,
    /// `SpeedControllerBlockEntity.targetSpeed`.
    target_speed: i32,
    /// `GaugeBlockEntity.dialTarget` and `color`.
    dial_target: f32,
    color: i32,
    sequencer: Sequencer,
}

impl Default for Extra {
    fn default() -> Self {
        Self {
            signal: 0,
            signal_changed: false,
            lazy_countdown: 0,
            target_speed: DEFAULT_CONTROLLER_SPEED,
            dial_target: 0.0,
            color: 0,
            sequencer: Sequencer::default(),
        }
    }
}

/// `InstructionSpeedModifiers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeedModifier {
    ForwardFast,
    Forward,
    Back,
    BackFast,
}

impl SpeedModifier {
    /// The Java name `NBTHelper.writeEnum` writes, in the enum's order.
    const NAMES: [&'static str; 4] = ["FORWARD_FAST", "FORWARD", "BACK", "BACK_FAST"];

    /// `value`.
    const fn value(self) -> i32 {
        match self {
            Self::ForwardFast => 2,
            Self::Forward => 1,
            Self::Back => -1,
            Self::BackFast => -2,
        }
    }

    /// An enum's ordinal, as a stream codec reads it.
    const fn from_ordinal(ordinal: i32) -> Option<Self> {
        Some(match ordinal {
            0 => Self::ForwardFast,
            1 => Self::Forward,
            2 => Self::Back,
            3 => Self::BackFast,
            _ => return None,
        })
    }

    /// `NBTHelper.readEnum`.
    fn from_nbt_name(name: &str) -> Option<Self> {
        Self::NAMES
            .iter()
            .position(|known| *known == name)
            .and_then(|ordinal| Self::from_ordinal(ordinal as i32))
    }
}

/// `Instruction`: one step of a sequenced gearshift's programme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Instruction {
    kind: SequencerInstructions,
    speed_modifier: SpeedModifier,
    value: i32,
}

impl Instruction {
    const fn new(
        instruction: SequencerInstructions,
        speed_modifier: SpeedModifier,
        value: i32,
    ) -> Self {
        Self {
            kind: instruction,
            speed_modifier,
            value,
        }
    }

    /// `Instruction.createDefault`.
    fn default_programme() -> Vec<Self> {
        vec![
            Self::new(SequencerInstructions::TurnAngle, SpeedModifier::Forward, 90),
            Self::new(SequencerInstructions::End, SpeedModifier::Forward, 1),
        ]
    }

    /// `getDuration`: the ticks the step takes from `current_progress` at
    /// `speed`; under way until a pulse comes where it is `AWAIT`.
    fn duration(self, current_progress: f32, speed: f32) -> i32 {
        let speed = (speed * self.speed_modifier.value() as f32).abs();
        let target = f64::from(self.value as f32 - current_progress);
        let ticks = match self.kind {
            // Always overshoot, the target stops early.
            SequencerInstructions::TurnAngle => {
                (target / f64::from(kinetics::convert_to_angular(speed))).ceil()
            }
            SequencerInstructions::TurnDistance => {
                (target / f64::from(kinetics::convert_to_linear(speed))).ceil()
            }
            SequencerInstructions::Delay => return target as i32,
            SequencerInstructions::Await => return -1,
            SequencerInstructions::End => return 0,
        };
        // Java casts the infinite overshoot of a standing shaft the hard way.
        (ticks as i32).wrapping_add(2)
    }

    /// `getTickProgress`.
    const fn tick_progress(self, speed: f32) -> f32 {
        match self.kind {
            SequencerInstructions::TurnAngle => kinetics::convert_to_angular(speed),
            SequencerInstructions::TurnDistance => kinetics::convert_to_linear(speed),
            SequencerInstructions::Delay => 1.0,
            SequencerInstructions::Await | SequencerInstructions::End => 0.0,
        }
    }

    /// `getSpeedModifier`.
    const fn speed_value(self) -> i32 {
        match self.kind {
            SequencerInstructions::TurnAngle | SequencerInstructions::TurnDistance => {
                self.speed_modifier.value()
            }
            SequencerInstructions::End
            | SequencerInstructions::Delay
            | SequencerInstructions::Await => 0,
        }
    }

    /// `onRedstonePulse`: whether a pulse moves the programme on.
    const fn continues_on_pulse(self) -> bool {
        matches!(self.kind, SequencerInstructions::Await)
    }

    /// `Instruction.serialize`.
    fn write(self, tag: &mut NbtCompound) {
        tag.put_string("Type", self.kind.nbt_name().to_owned());
        tag.put_string(
            "Modifier",
            SpeedModifier::NAMES[self.speed_modifier as usize].to_owned(),
        );
        tag.put_int("Value", self.value);
    }

    /// `Instruction.deserialize`.
    fn read(tag: &NbtCompound) -> Self {
        Self::new(
            tag.get_string("Type")
                .and_then(SequencerInstructions::from_nbt_name)
                .unwrap_or(SequencerInstructions::TurnAngle),
            tag.get_string("Modifier")
                .and_then(SpeedModifier::from_nbt_name)
                .unwrap_or(SpeedModifier::Forward),
            tag.get_int("Value").unwrap_or(0),
        )
    }
}

impl SequencerInstructions {
    /// The enum's ordinal, as a stream codec reads it.
    const fn from_ordinal(ordinal: i32) -> Option<Self> {
        Some(match ordinal {
            0 => Self::TurnAngle,
            1 => Self::TurnDistance,
            2 => Self::Delay,
            3 => Self::Await,
            4 => Self::End,
            _ => return None,
        })
    }
}

/// `SequencedGearshiftBlockEntity`'s programme and where it is in it.
#[derive(Debug, Clone)]
pub(crate) struct Sequencer {
    /// `instructions`.
    instructions: Vec<Instruction>,
    /// `currentInstruction`, -1 when idle.
    current: i32,
    /// `currentInstructionDuration`.
    duration: i32,
    /// `currentInstructionProgress`.
    progress: f32,
    timer: i32,
    /// `poweredPreviously`.
    powered_previously: bool,
}

impl Default for Sequencer {
    fn default() -> Self {
        Self {
            instructions: Instruction::default_programme(),
            current: -1,
            duration: -1,
            progress: 0.0,
            timer: 0,
            powered_previously: false,
        }
    }
}

impl Sequencer {
    const fn is_idle(&self) -> bool {
        self.current == -1
    }

    /// `getInstruction`.
    fn get(&self, index: i32) -> Option<Instruction> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.instructions.get(index).copied())
    }

    /// `getModifier`: what the far half turns at, 0 while idle.
    fn modifier(&self) -> i32 {
        self.get(self.current).map_or(0, Instruction::speed_value)
    }
}

impl KineticBlockEntity {
    pub(super) fn extra(&self) -> MutexGuard<'_, Extra> {
        self.extra
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the relay is of the given kind.
    pub(super) fn relay_is(&self, relay: Relay) -> bool {
        self.relay == relay
    }

    /// `ChainGearshiftBlockEntity.getModifier`.
    pub(super) fn chain_modifier(&self) -> f32 {
        chain_modifier_for_signal(self.extra().signal)
    }

    /// `SequencedGearshiftBlockEntity.getModifier`.
    pub(super) fn sequencer_modifier(&self) -> f32 {
        self.extra().sequencer.modifier() as f32
    }

    /// `ChainGearshiftBlockEntity.neighbourChanged`.
    pub(super) fn chain_signal_changed(&self, world: &Arc<World>) {
        if i32::from(best_neighbor_signal(world, &self.position)) != self.extra().signal {
            self.extra().signal_changed = true;
        }
    }

    /// The own part of `tick` of the relay with a setting or a programme,
    /// after the kinetics'.
    pub(super) fn tick_relay(&self, world: &Arc<World>) {
        match self.relay {
            Relay::ChainGearshift => {
                // `SyncedBlockEntity.tick`: now and then a `lazyTick`, which
                // looks at the signal as a neighbour change does.
                if self.extra().lazy_countdown > 0 {
                    self.extra().lazy_countdown -= 1;
                } else {
                    self.extra().lazy_countdown = CHAIN_GEARSHIFT_LAZY_RATE;
                    self.chain_signal_changed(world);
                }
                if std::mem::take(&mut self.extra().signal_changed) {
                    let signal = i32::from(best_neighbor_signal(world, &self.position));
                    self.extra().signal = signal;
                    // `analogSignalChanged`: the block settles its speed anew.
                    if let Some(entity) = world.get_block_entity(&self.position) {
                        kinetics::reattach(world, &entity);
                    }
                }
            }
            Relay::Sequencer => self.sequencer_tick(world),
            Relay::SpeedGauge
            | Relay::StressGauge
            | Relay::SpeedController
            | Relay::Plain
            | Relay::Clutch
            | Relay::Gearshift
            | Relay::Gearbox
            | Relay::DirectionalGearshift => {}
        }
    }

    /// `SequencedGearshiftBlockEntity.tick`, the part after `super.tick`.
    fn sequencer_tick(&self, world: &Arc<World>) {
        let Some(entity) = world.get_block_entity(&self.position) else {
            return;
        };
        let speed = kinetics::speed(&entity).unwrap_or(0.0);
        let next = {
            let mut extra = self.extra();
            let sequencer = &mut extra.sequencer;
            if sequencer.is_idle() || sequencer.duration < 0 {
                return;
            }
            if sequencer.timer < sequencer.duration {
                sequencer.timer += 1;
                if let Some(step) = sequencer.get(sequencer.current) {
                    sequencer.progress += step.tick_progress(speed);
                }
                return;
            }
            sequencer.current + 1
        };
        self.sequencer_run(world, &entity, next);
    }

    /// `SequencedGearshiftBlockEntity.run`: the programme goes to step
    /// `index`, or ends where there is none.
    fn sequencer_run(&self, world: &Arc<World>, entity: &Arc<dyn BlockEntity>, index: i32) {
        let step = self
            .extra()
            .sequencer
            .get(index)
            .filter(|step| step.kind != SequencerInstructions::End);
        let Some(step) = step else {
            if self.extra().sequencer.modifier() != 0 {
                kinetics::detach(world, &self.position);
            }
            self.set_sequencer_step(-1, -1);
            kinetics::edit(entity, |data| data.sequence = None);
            if block_receives_redstone_power(world, &self.position) {
                world.update_block_entity(entity);
            } else {
                self.sequencer_step_state(world, 0);
            }
            return;
        };
        let speed = kinetics::theoretical_speed(entity).unwrap_or(0.0);
        let sequence = SequenceContext::from_gearshift(
            step.kind,
            speed * step.speed_value() as f32,
            step.value,
        );
        self.set_sequencer_step(index, step.duration(0.0, speed));
        kinetics::detach(world, &self.position);
        kinetics::edit(entity, |data| data.sequence = sequence);
        self.sequencer_step_state(world, index + 1);
    }

    /// The programme starts step `current`, `duration` ticks long, from
    /// zero.
    fn set_sequencer_step(&self, current: i32, duration: i32) {
        let mut extra = self.extra();
        extra.sequencer.current = current;
        extra.sequencer.duration = duration;
        extra.sequencer.progress = 0.0;
        extra.sequencer.timer = 0;
    }

    /// The block's `state` property: the step it is on, 0 when idle.
    fn sequencer_step_state(&self, world: &Arc<World>, step: i32) {
        let state = world.get_block_state_id(&self.position);
        if let Some(next) = with_number(Block::from_state_id(state), state, "state", step) {
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }
    }

    /// `SequencedGearshiftBlockEntity.onRedstoneUpdate`, by a redstone
    /// change while the block's `state` says `is_running`.
    pub(super) fn sequencer_redstone_update(
        &self,
        world: &Arc<World>,
        is_powered: bool,
        is_running: bool,
    ) {
        let Some(entity) = world.get_block_entity(&self.position) else {
            return;
        };
        let (idle, flank) = {
            let mut extra = self.extra();
            let sequencer = &mut extra.sequencer;
            // `risingFlank`: a pulse carries an `AWAIT` step on.
            let flank = !sequencer.powered_previously
                && is_powered
                && sequencer
                    .get(sequencer.current)
                    .is_some_and(Instruction::continues_on_pulse);
            sequencer.powered_previously = is_powered;
            (sequencer.is_idle(), flank.then_some(sequencer.current + 1))
        };
        if let Some(next) = flank {
            self.sequencer_run(world, &entity, next);
            return;
        }
        if !idle || is_powered == is_running {
            return;
        }
        if !block_receives_redstone_power(world, &self.position) {
            self.sequencer_step_state(world, 0);
            return;
        }
        if kinetics::speed(&entity).unwrap_or(0.0) == 0.0 {
            return;
        }
        self.sequencer_run(world, &entity, 0);
    }

    /// `onSpeedChanged` of the relays that act on it.
    pub(super) fn relay_speed_changed(&self, world: &Arc<World>, previous: f32) {
        let Some(entity) = world.get_block_entity(&self.position) else {
            return;
        };
        let speed = kinetics::speed(&entity).unwrap_or(0.0);
        match self.relay {
            Relay::SpeedGauge => {
                let mut extra = self.extra();
                extra.dial_target = speed_dial_target(speed);
                extra.color = mix_colors(speed_level_color(speed), 0xffffff, 0.25);
            }
            Relay::StressGauge => {
                if speed == 0.0 {
                    self.extra().dial_target = 0.0;
                } else {
                    self.stress_gauge_read_network(kinetics::data(&entity));
                }
            }
            Relay::Sequencer => self.sequencer_speed_changed(world, &entity, speed, previous),
            _ => return,
        }
        world.update_block_entity(&entity);
    }

    /// `SequencedGearshiftBlockEntity.onSpeedChanged`: the step's time
    /// follows the new speed, and a stop ends the programme.
    fn sequencer_speed_changed(
        &self,
        world: &Arc<World>,
        entity: &Arc<dyn BlockEntity>,
        speed: f32,
        previous: f32,
    ) {
        let theoretical = kinetics::theoretical_speed(entity).unwrap_or(0.0);
        let mut extra = self.extra();
        let sequencer = &mut extra.sequencer;
        if sequencer.is_idle() || previous.abs() == speed.abs() {
            return;
        }
        let Some(step) = sequencer.get(sequencer.current) else {
            return;
        };
        if speed == 0.0 {
            drop(extra);
            self.sequencer_run(world, entity, -1);
            return;
        }
        sequencer.duration = step.duration(sequencer.progress, theoretical);
        sequencer.timer = 0;
    }

    /// The end of `updateFromNetwork` of the stressometer: its dial shows
    /// the network's load.
    pub(super) fn relay_network_updated(&self, world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
        if self.relay != Relay::StressGauge {
            return;
        }
        self.stress_gauge_read_network(kinetics::data(entity));
        world.update_block_entity(entity);
    }

    /// `StressGaugeBlockEntity.updateFromNetwork`.
    fn stress_gauge_read_network(&self, data: kinetics::KineticData) {
        let mut extra = self.extra();
        extra.dial_target = if data.over_stressed {
            1.125
        } else if data.capacity == 0.0 {
            0.0
        } else {
            data.stress / data.capacity
        };
        let load = extra.dial_target;
        extra.color = if load <= 0.0 {
            extra.color
        } else if load < 0.5 {
            mix_colors(0x00ff00, 0xffff00, load * 2.0)
        } else if load < 1.0 {
            mix_colors(0xffff00, 0xff0000, load * 2.0 - 1.0)
        } else {
            0xff0000
        };
    }

    /// `GaugeBlock` and `SequencedGearshiftBlock.getAnalogOutputSignal`.
    fn comparator_output(&self, state: BlockStateId) -> u8 {
        match self.relay {
            Relay::SpeedGauge | Relay::StressGauge => {
                (self.extra().dial_target * 14.0).clamp(0.0, 15.0).ceil() as u8
            }
            Relay::Sequencer => mods::state_prop(state, "state")
                .and_then(|step| step.parse::<u8>().ok())
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// The relays' own NBT.
    pub(super) fn write_extra(&self, nbt: &mut NbtCompound) {
        let extra = self.extra();
        match self.relay {
            Relay::ChainGearshift => {
                nbt.put_int("Signal", extra.signal);
            }
            Relay::SpeedController => {
                nbt.put_int("ScrollValue", extra.target_speed);
            }
            Relay::SpeedGauge | Relay::StressGauge => {
                nbt.put_float("Value", extra.dial_target);
                nbt.put_int("Color", extra.color);
            }
            Relay::Sequencer => {
                let sequencer = &extra.sequencer;
                nbt.put_int("InstructionIndex", sequencer.current);
                nbt.put_int("InstructionDuration", sequencer.duration);
                nbt.put_float("InstructionProgress", sequencer.progress);
                nbt.put_int("Timer", sequencer.timer);
                nbt.put_bool("PrevPowered", sequencer.powered_previously);
                let list = sequencer
                    .instructions
                    .iter()
                    .map(|step| {
                        let mut tag = NbtCompound::new();
                        step.write(&mut tag);
                        NbtTag::Compound(tag)
                    })
                    .collect();
                nbt.put_list("Instructions", list);
            }
            Relay::Plain
            | Relay::Clutch
            | Relay::Gearshift
            | Relay::Gearbox
            | Relay::DirectionalGearshift => {}
        }
    }

    /// The same, read back.
    pub(super) fn read_extra(&self, nbt: &NbtCompound) {
        let mut extra = self.extra();
        match self.relay {
            Relay::ChainGearshift => {
                extra.signal = nbt.get_int("Signal").unwrap_or(0);
            }
            Relay::SpeedController => {
                extra.target_speed = nbt.get_int("ScrollValue").unwrap_or(0);
            }
            Relay::SpeedGauge | Relay::StressGauge => {
                extra.dial_target = nbt.get_float("Value").unwrap_or(0.0);
                extra.color = nbt.get_int("Color").unwrap_or(0);
            }
            Relay::Sequencer => {
                let sequencer = &mut extra.sequencer;
                sequencer.current = nbt.get_int("InstructionIndex").unwrap_or(-1);
                sequencer.duration = nbt.get_int("InstructionDuration").unwrap_or(-1);
                sequencer.progress = nbt.get_float("InstructionProgress").unwrap_or(0.0);
                sequencer.timer = nbt.get_int("Timer").unwrap_or(0);
                sequencer.powered_previously = nbt.get_bool("PrevPowered").unwrap_or(false);
                if let Some(list) = nbt.get_list("Instructions")
                    && !list.is_empty()
                {
                    sequencer.instructions = list
                        .iter()
                        .filter_map(|tag| {
                            if let NbtTag::Compound(tag) = tag {
                                Some(Instruction::read(tag))
                            } else {
                                None
                            }
                        })
                        .collect();
                }
            }
            Relay::Plain
            | Relay::Clutch
            | Relay::Gearshift
            | Relay::Gearbox
            | Relay::DirectionalGearshift => {}
        }
    }

    /// `KineticScrollValueBehaviour.getValueSettings` of the controller.
    fn controller_settings(&self) -> (i32, i32) {
        let value = self.extra().target_speed;
        (i32::from(value >= 0), value.abs())
    }

    /// `KineticScrollValueBehaviour.setValue`, with the controller's
    /// `updateTargetRotation`.
    fn set_controller_speed(&self, world: &Arc<World>, entity: &Arc<dyn BlockEntity>, value: i32) {
        let changed = {
            let mut extra = self.extra();
            let value = value.clamp(-(MAX_ROTATION_SPEED as i32), MAX_ROTATION_SPEED as i32);
            let changed = extra.target_speed != value;
            extra.target_speed = value;
            changed
        };
        if changed {
            kinetics::reattach(world, entity);
            world.update_block_entity(entity);
        }
    }
}

/// `ChainGearshiftBlockEntity.getModifierForSignal`.
fn chain_modifier_for_signal(signal: i32) -> f32 {
    if signal == 0 {
        1.0
    } else {
        1.0 + (signal + 1) as f32 / 16.0
    }
}

/// `SpeedGaugeBlockEntity.getDialTarget`.
fn speed_dial_target(speed: f32) -> f32 {
    let speed = speed.abs();
    let lerp = |delta: f32, start: f32, end: f32| start + delta * (end - start);
    if speed == 0.0 {
        0.0
    } else if speed < MEDIUM_SPEED {
        lerp(speed / MEDIUM_SPEED, 0.0, 0.45)
    } else if speed < FAST_SPEED {
        lerp(
            (speed - MEDIUM_SPEED) / (FAST_SPEED - MEDIUM_SPEED),
            0.45,
            0.75,
        )
    } else {
        lerp(
            (speed - FAST_SPEED) / (MAX_ROTATION_SPEED - FAST_SPEED),
            0.75,
            1.125,
        )
    }
}

/// `IRotate.SpeedLevel.of(speed).getColor`.
const fn speed_level_color(speed: f32) -> i32 {
    let speed = speed.abs();
    if speed >= FAST_SPEED {
        0xff55ff
    } else if speed >= MEDIUM_SPEED {
        0x0084ff
    } else if speed >= 1.0 {
        0x22ff22
    } else {
        0x000000
    }
}

/// `Color.mixColors`.
fn mix_colors(color1: i32, color2: i32, w: f32) -> i32 {
    let mix = |shift: u32| {
        let a = ((color1 >> shift) & 0xff) as f32;
        let b = ((color2 >> shift) & 0xff) as f32;
        (a + (b - a) * w) as i32
    };
    (mix(24) << 24) + (mix(16) << 16) + (mix(8) << 8) + mix(0)
}

/// `SpeedControllerBlockEntity.getConveyedSpeed`: what the cogwheel and the
/// controller under it agree on, seen from `targeting_controller`.
pub(crate) fn controller_conveyed_speed(
    cogwheel: &Arc<dyn BlockEntity>,
    controller: &Arc<dyn BlockEntity>,
    targeting_controller: bool,
) -> f32 {
    let Some(entity) = controller.as_any().downcast_ref::<KineticBlockEntity>() else {
        return 0.0;
    };
    if entity.relay != Relay::SpeedController {
        return 0.0;
    }
    let speed = kinetics::theoretical_speed(controller).unwrap_or(0.0);
    let wheel_speed = kinetics::theoretical_speed(cogwheel).unwrap_or(0.0);
    let desired = desired_output_speed(
        entity,
        cogwheel,
        controller,
        targeting_controller,
        speed,
        wheel_speed,
    );
    let compare = if targeting_controller {
        speed
    } else {
        wheel_speed
    };
    if desired >= 0.0 && compare >= 0.0 {
        desired.max(compare)
    } else if desired < 0.0 && compare < 0.0 {
        desired.min(compare)
    } else {
        desired
    }
}

/// `SpeedControllerBlockEntity.getDesiredOutputSpeed`.
fn desired_output_speed(
    controller: &KineticBlockEntity,
    cogwheel: &Arc<dyn BlockEntity>,
    controller_entity: &Arc<dyn BlockEntity>,
    targeting_controller: bool,
    speed: f32,
    wheel_speed: f32,
) -> f32 {
    let target = controller.extra().target_speed as f32;
    if target == 0.0 {
        return 0.0;
    }
    if targeting_controller && wheel_speed == 0.0 {
        return 0.0;
    }
    let Some(source) = kinetics::data(controller_entity).source else {
        return if targeting_controller { target } else { 0.0 };
    };
    let wheel_powers_controller = source == cogwheel.get_position();
    if wheel_powers_controller {
        return if targeting_controller {
            target
        } else {
            wheel_speed
        };
    }
    if targeting_controller { speed } else { target }
}

/// Whether `face` points the positive way of its axis.
pub(super) fn is_positive(face: BlockDirection) -> bool {
    match face.to_axis() {
        Axis::X => face == BlockDirection::East,
        Axis::Y => face == BlockDirection::Up,
        Axis::Z => face == BlockDirection::South,
    }
}

/// The `axis` property of a state, Create's `AXIS` or `HORIZONTAL_AXIS`.
pub(super) fn axis_of_state(state: BlockStateId) -> Option<Axis> {
    match mods::state_prop(state, "axis") {
        Some("x") => Some(Axis::X),
        Some("y") => Some(Axis::Y),
        Some("z") => Some(Axis::Z),
        _ => None,
    }
}

/// The `axis_along_first` property of a state.
pub(super) fn along_first_of(state: BlockStateId) -> bool {
    mods::state_prop(state, "axis_along_first") == Some("true")
}

/// `state` with its boolean property `name` the other way (`cycle`).
pub(super) fn toggled(block: &Block, state: BlockStateId, name: &str) -> Option<BlockStateId> {
    let next = if mods::state_prop(state, name) == Some("true") {
        "false"
    } else {
        "true"
    };
    with(block, state, name, next)
}

/// `state` with its integer property `name` set to `value`.
pub(super) fn with_number(
    block: &Block,
    state: BlockStateId,
    name: &str,
    value: i32,
) -> Option<BlockStateId> {
    let text = value.to_string();
    let next: Vec<(&str, &str)> = mods::state_props(state)
        .iter()
        .map(|(key, old)| (*key, if *key == name { text.as_str() } else { *old }))
        .collect();
    mods::state_with(block, &next).map(|state| state.id)
}

/// `state` with two of its properties replaced.
pub(super) fn with_two(
    block: &Block,
    state: BlockStateId,
    first: (&str, &str),
    second: (&str, &str),
) -> Option<BlockStateId> {
    let next: Vec<(&str, &str)> = mods::state_props(state)
        .iter()
        .map(|(key, old)| {
            (
                *key,
                match *key {
                    key if key == first.0 => first.1,
                    key if key == second.0 => second.1,
                    _ => *old,
                },
            )
        })
        .collect();
    mods::state_with(block, &next).map(|state| state.id)
}

/// `EncasableBlock.tryEncase` and `playEncaseSound`: the casing in hand
/// goes around the block at `position`; `Some` of what came of it, `None`
/// when the item encases nothing here.
pub(super) fn try_encase(args: &mut UseWithItemArgs<'_>) -> Option<BlockActionResult> {
    if args.player.get_entity().is_sneaking() || !args.player.may_build() {
        return Some(BlockActionResult::PassToDefaultBlockAction);
    }
    // `EncasingRegistry`: which casing encases the block into what. An
    // Aeronautics envelope encases a shaft too, and is spent doing so
    // (`EnvelopeEncasedShaftBlock.handleEncasing`).
    let envelope = crate::mods::aeronautics::envelope::encases(args.item_stack, args.block.name);
    let encased = if let Some(encased) = envelope {
        encased
    } else {
        match (
            crate::mods::is_item(args.item_stack, "create:brass_casing"),
            crate::mods::is_item(args.item_stack, "create:andesite_casing"),
            args.block.name,
        ) {
            (true, _, "create:shaft") => "create:brass_encased_shaft",
            (_, true, "create:shaft") => "create:andesite_encased_shaft",
            (true, _, "create:cogwheel") => "create:brass_encased_cogwheel",
            (_, true, "create:cogwheel") => "create:andesite_encased_cogwheel",
            (true, _, "create:large_cogwheel") => "create:brass_encased_large_cogwheel",
            (_, true, "create:large_cogwheel") => "create:andesite_encased_large_cogwheel",
            _ => return None,
        }
    };
    let Some(encased) = Block::from_registry_key(encased) else {
        return Some(BlockActionResult::PassToDefaultBlockAction);
    };
    let state = args.world.get_block_state_id(args.position);
    let Some(axis) = axis_of_state(state) else {
        return Some(BlockActionResult::PassToDefaultBlockAction);
    };
    let default = encased.default_state.id;
    let mut next = with(encased, default, "axis", blocks::axis_name(axis)).unwrap_or(default);
    // `EncasedCogwheelBlock.handleEncasing`: an end by a shaft gets a shaft.
    for direction in BlockDirection::all() {
        if direction.to_axis() != axis {
            continue;
        }
        let side = args.position.offset(direction.to_offset());
        let (side_block, side_state) = args.world.get_block_and_state(&side);
        if rotation(side_block, side_state.id)
            .is_some_and(|it| it.has_shaft_towards(side_state.id, direction.opposite()))
            && let Some(with_shaft) = toggled(
                encased,
                next,
                if is_positive(direction) {
                    "top_shaft"
                } else {
                    "bottom_shaft"
                },
            )
        {
            next = with_shaft;
        }
    }
    kinetics::switch_to_block_state(args.world, args.position, next);
    // `playEncaseSound`: the new block's placing sound, a little lower.
    args.world.play_sound_fine(
        Sound::BlockStonePlace,
        SoundCategory::Blocks,
        &args.position.to_centered_f64(),
        1.0,
        0.8,
    );
    if envelope.is_some() && args.player.gamemode.load() != pumpkin_util::GameMode::Creative {
        args.item_stack.decrement(1);
    }
    Some(BlockActionResult::SuccessServer)
}

/// `IWrenchable.onSneakWrenched` as the encased blocks have it: the wrench
/// takes the casing off, leaving the block that was in it.
pub(crate) fn unwrap_wrenched(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if !args.player.may_build() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    unwrap_encased(args)
}

/// `EncasedCogwheelBlock` and `EncasedShaftBlock.onSneakWrenched`.
fn unwrap_encased(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    let bare = match args.block.name {
        "create:andesite_encased_shaft" | "create:brass_encased_shaft" => "create:shaft",
        "create:andesite_encased_cogwheel" | "create:brass_encased_cogwheel" => "create:cogwheel",
        "create:andesite_encased_large_cogwheel" | "create:brass_encased_large_cogwheel" => {
            "create:large_cogwheel"
        }
        // An envelope-encased shaft leaves a shaft.
        name if crate::mods::aeronautics::envelope::is_encased_shaft(name) => "create:shaft",
        _ => return BlockActionResult::PassToDefaultBlockAction,
    };
    let Some(bare) = Block::from_registry_key(bare) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let state = args.world.get_block_state_id(args.position);
    destroy_particles(args.world, args.position, state);
    let next = axis_of_state(state)
        .and_then(|axis| with(bare, bare.default_state.id, "axis", blocks::axis_name(axis)))
        .unwrap_or(bare.default_state.id);
    kinetics::switch_to_block_state(args.world, args.position, next);
    BlockActionResult::SuccessServer
}

/// `LevelEvent.PARTICLES_DESTROY_BLOCK` for the block that goes.
pub(in crate::mods) fn destroy_particles(
    world: &Arc<World>,
    position: &BlockPos,
    state: BlockStateId,
) {
    let packet = CLevelEvent {
        event: PARTICLES_DESTROY_BLOCK,
        location: *position,
        data: i32::from(state.as_u16()),
        disable_relative_volume: false,
    };
    world.broadcast_to_chunk(position.chunk_position(), &packet);
}

/// Create's `EncasedCogwheelBlock`: a cogwheel in a casing, with a shaft on
/// an end only where one was given it.
pub struct EncasedCogwheelBlock<const LARGE: bool>;

impl<const LARGE: bool> BlockMetadata for EncasedCogwheelBlock<LARGE> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            if LARGE {
                &[
                    "create:andesite_encased_large_cogwheel",
                    "create:brass_encased_large_cogwheel",
                ]
            } else {
                &[
                    "create:andesite_encased_cogwheel",
                    "create:brass_encased_cogwheel",
                ]
            },
        )
    }
}

impl<const LARGE: bool> BlockBehaviour for EncasedCogwheelBlock<LARGE> {
    /// `getStateForPlacement`: as a shaft's, on the axis of the small
    /// cogwheel it is placed on.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let state = blocks::shaft_on(&args);
        let placed_on = args.position.offset(args.direction.to_offset());
        let (block, placed_on_state) = args.world.get_block_and_state(&placed_on);
        rotation(block, placed_on_state.id)
            .filter(|it| it.cog == Cog::Small)
            .and_then(|it| with(args.block, state, "axis", blocks::axis_name(it.axis)))
            .unwrap_or(state)
    }

    /// `canSurvive` by `isValidCogwheelPosition`.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        blocks::cogs_survive(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `onWrenched`: a wrench on an end gives or takes that end's shaft,
    /// anywhere else turns the block; sneaking takes the casing off.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if args.player.get_entity().is_sneaking() {
                return unwrap_encased(&args);
            }
            let state = args.world.get_block_state_id(args.position);
            let clicked = *args.hit.face;
            if Some(clicked.to_axis()) == axis_of_state(state) {
                let next = toggled(
                    args.block,
                    state,
                    if is_positive(clicked) {
                        "top_shaft"
                    } else {
                        "bottom_shaft"
                    },
                )
                .unwrap_or(state);
                kinetics::switch_to_block_state(args.world, args.position, next);
                wrench::rotate_sound(args.world, args.position);
                return BlockActionResult::SuccessServer;
            }
        }
        blocks::wrenched(&args)
    }
}

/// Create's `ChainDriveBlock`, and its adjustable gearshift: a shaft with a
/// chain through it that turns the other chain drives of its line.
pub struct ChainDriveBlock<const GEARSHIFT: bool>;

impl<const GEARSHIFT: bool> BlockMetadata for ChainDriveBlock<GEARSHIFT> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            if GEARSHIFT {
                &["create:adjustable_chain_gearshift"]
            } else {
                &["create:encased_chain_drive"]
            },
        )
    }
}

impl<const GEARSHIFT: bool> BlockBehaviour for ChainDriveBlock<GEARSHIFT> {
    /// `getStateForPlacement`: the axis of the shafts beside it, or the way
    /// the player looks, and the parts its neighbours' chains give it;
    /// powered as the redstone has it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let default = args.block.default_state.id;
        let looking = args.player.get_entity().get_entity_facing_order()[0]
            .to_block_direction()
            .to_axis();
        let axis = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            blocks::preferred_axis(args.world, args.position).unwrap_or(looking)
        };
        let mut state =
            with(args.block, default, "axis", blocks::axis_name(axis)).unwrap_or(default);
        if GEARSHIFT {
            state = with(
                args.block,
                state,
                "powered",
                if block_receives_redstone_power(args.world, args.position) {
                    "true"
                } else {
                    "false"
                },
            )
            .unwrap_or(state);
        }
        for facing in BlockDirection::all() {
            if facing.to_axis() == axis {
                continue;
            }
            let side = args.position.offset(facing.to_offset());
            let (side_block, side_state) = args.world.get_block_and_state(&side);
            state = chain_drive_update_shape(args.block, state, facing, side_block, side_state.id);
        }
        state
    }

    /// `ChainGearshiftBlock.onPlace`: the block looks at its signal at once.
    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
        if GEARSHIFT
            && let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(relay) = entity.as_any().downcast_ref::<KineticBlockEntity>()
        {
            relay.chain_signal_changed(args.world);
        }
    }

    /// `updateShape`.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if Some(args.direction.to_axis()) == axis_of_state(args.state_id) {
            return args.state_id;
        }
        let (neighbour_block, _) = args.world.get_block_and_state(args.neighbor_position);
        chain_drive_update_shape(
            args.block,
            args.state_id,
            args.direction,
            neighbour_block,
            args.neighbor_state_id,
        )
    }

    /// `ChainGearshiftBlock.neighborChanged`, and `updateShape` against
    /// every side, so a chain finds its parts as its line changes.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if GEARSHIFT {
            if let Some(entity) = args.world.get_block_entity(args.position)
                && let Some(relay) = entity.as_any().downcast_ref::<KineticBlockEntity>()
            {
                relay.chain_signal_changed(args.world);
            }
            let state = args.world.get_block_state_id(args.position);
            let powered = mods::state_prop(state, "powered") == Some("true");
            let now = block_receives_redstone_power(args.world, args.position);
            if powered != now
                && let Some(next) = with(
                    args.block,
                    state,
                    "powered",
                    if now { "true" } else { "false" },
                )
            {
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
            }
        }
        let mut state = args.world.get_block_state_id(args.position);
        for direction in BlockDirection::all() {
            let side = args.position.offset(direction.to_offset());
            let (side_block, side_state) = args.world.get_block_and_state(&side);
            state =
                chain_drive_update_shape(args.block, state, direction, side_block, side_state.id);
        }
        if state != args.world.get_block_state_id(args.position) {
            args.world
                .set_block_state(args.position, state, BlockFlags::NOTIFY_ALL);
        }
    }

    /// `getRotatedBlockState` and `updateAfterWrenched`: a wrench turns the
    /// shaft's axis, and the chain finds its parts anew.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        if !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        wrenched_chain_drive(&args)
    }

    /// `shouldCheckWeakPower`.
    fn should_check_weak_power(&self, _state: &BlockState) -> bool {
        false
    }
}

/// `ChainDriveBlock.updateShape`: how the block's chain meets the
/// neighbour `face` way.
fn chain_drive_update_shape(
    block: &Block,
    state: BlockStateId,
    face: BlockDirection,
    neighbour: &Block,
    neighbour_state: BlockStateId,
) -> BlockStateId {
    let Some(axis) = axis_of_state(state) else {
        return state;
    };
    let mut part = chain_part(state);
    let mut along_first = along_first_of(state);
    let connection_axis = chain_connection_axis(axis, along_first);
    let face_axis = face.to_axis();
    let facing_along_first = if axis == Axis::X {
        face_axis == Axis::Y
    } else {
        face_axis == Axis::X
    };
    let positive = is_positive(face);
    let set = |part: ChainPart, along_first: bool| {
        with_two(
            block,
            state,
            ("part", chain_part_name(part)),
            (
                "axis_along_first",
                if along_first { "true" } else { "false" },
            ),
        )
        .unwrap_or(state)
    };
    if axis == face_axis {
        return state;
    }
    if !rotation::is_chain_drive(neighbour) {
        if facing_along_first != along_first || part == ChainPart::None {
            return state;
        }
        if part == ChainPart::Middle {
            return set(
                if positive {
                    ChainPart::End
                } else {
                    ChainPart::Start
                },
                along_first,
            );
        }
        if (part == ChainPart::Start) == positive {
            return set(ChainPart::None, along_first);
        }
        return state;
    }
    let other_part = chain_part(neighbour_state);
    let Some(other_axis) = axis_of_state(neighbour_state) else {
        return state;
    };
    let other_connection_axis = chain_connection_axis(other_axis, along_first_of(neighbour_state));
    if other_axis == face_axis {
        return state;
    }
    if other_part != ChainPart::None && other_connection_axis != face_axis {
        return state;
    }
    if part == ChainPart::None {
        part = if positive {
            ChainPart::Start
        } else {
            ChainPart::End
        };
        along_first = facing_along_first;
    } else if connection_axis != face_axis {
        return state;
    }
    if (part == ChainPart::Start) != positive {
        part = ChainPart::Middle;
    }
    set(part, along_first)
}

/// `ChainDriveBlock.Part`'s names in a state.
const fn chain_part_name(part: ChainPart) -> &'static str {
    match part {
        ChainPart::Start => "start",
        ChainPart::Middle => "middle",
        ChainPart::End => "end",
        ChainPart::None => "none",
    }
}

/// `ChainDriveBlock.onWrenched`: the turned state's axis, on a fresh state
/// whose parts the neighbours give it.
fn wrenched_chain_drive(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    let state = args.world.get_block_state_id(args.position);
    let clicked = *args.hit.face;
    let targeted = if chain_part(state) == ChainPart::None {
        clicked
    } else {
        let connection = chain_connection_axis(
            axis_of_state(state).unwrap_or(Axis::Y),
            along_first_of(state),
        );
        positive_of(connection)
    };
    let Some(rotated) = wrench::rotated(args.block, state, targeted) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if !wrench::lives(args.world, args.block, rotated, args.position) {
        return BlockActionResult::Pass;
    }
    let Some(axis) = axis_of_state(rotated) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let default = args.block.default_state.id;
    let mut next = with(args.block, default, "axis", blocks::axis_name(axis)).unwrap_or(default);
    if mods::state_props(next)
        .iter()
        .any(|(key, _)| *key == "powered")
    {
        next = with(
            args.block,
            next,
            "powered",
            if block_receives_redstone_power(args.world, args.position) {
                "true"
            } else {
                "false"
            },
        )
        .unwrap_or(next);
    }
    for facing in BlockDirection::all() {
        if facing.to_axis() == axis {
            continue;
        }
        let side = args.position.offset(facing.to_offset());
        let (side_block, side_state) = args.world.get_block_and_state(&side);
        next = chain_drive_update_shape(args.block, next, facing, side_block, side_state.id);
    }
    wrench::apply(args.world, args.block, args.position, state, next)
}

/// The positive direction of `axis`.
const fn positive_of(axis: Axis) -> BlockDirection {
    match axis {
        Axis::X => BlockDirection::East,
        Axis::Y => BlockDirection::Up,
        Axis::Z => BlockDirection::South,
    }
}

/// Create's `SpeedControllerBlock`: the large cogwheel lying on it turns at
/// the speed its value box sets.
pub struct SpeedControllerBlock;

impl BlockMetadata for SpeedControllerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:rotation_speed_controller"])
    }
}

impl BlockBehaviour for SpeedControllerBlock {
    /// `getStateForPlacement`: across the large cogwheel above it, else as
    /// a `HorizontalAxisKineticBlock`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let default = args.block.default_state.id;
        let above = args.world.get_block_and_state(&args.position.up());
        if let Some(cog) = rotation(above.0, above.1.id)
            && cog.cog == Cog::Large
            && cog.axis != Axis::Y
        {
            let across = if cog.axis == Axis::X {
                Axis::Z
            } else {
                Axis::X
            };
            return with(args.block, default, "axis", blocks::axis_name(across)).unwrap_or(default);
        }
        horizontal_axis_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `KineticScrollValueBehaviour.setValueSettings`: the value box sets the
    /// speed, and its first row the way it turns.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(relay) = entity
            .as_any()
            .downcast_ref::<KineticBlockEntity>()
            .filter(|relay| relay.relay_is(Relay::SpeedController))
        else {
            return;
        };
        let value = args.settings.value.max(1);
        if (args.settings.row, args.settings.value) != relay.controller_settings() {
            feedback_sound(args.world, args.position);
        }
        relay.set_controller_speed(
            args.world,
            &entity,
            if args.settings.row == 0 {
                -value
            } else {
                value
            },
        );
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        blocks::wrenched(&args)
    }
}

/// `HorizontalAxisKineticBlock.getStateForPlacement`: the one horizontal
/// axis the shafts beside it lie on, else across the way the player faces.
fn horizontal_axis_on(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let default = args.block.default_state.id;
    let mut preferred: Option<Axis> = None;
    for direction in BlockDirection::all() {
        if !direction.is_horizontal() {
            continue;
        }
        let side = args.position.offset(direction.to_offset());
        let (block, state) = args.world.get_block_and_state(&side);
        if rotation(block, state.id)
            .is_some_and(|it| it.has_shaft_towards(state.id, direction.opposite()))
        {
            if preferred.is_some_and(|axis| axis != direction.to_axis()) {
                preferred = None;
                break;
            }
            preferred = Some(direction.to_axis());
        }
    }
    let axis = preferred.unwrap_or_else(|| {
        args.player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
            .clockwise_around(Axis::Y)
            .to_axis()
    });
    with(args.block, default, "axis", blocks::axis_name(axis)).unwrap_or(default)
}

/// Create's `GaugeBlock`: the speedometer and the stressometer.
pub struct GaugeBlock<const STRESS: bool>;

impl<const STRESS: bool> BlockMetadata for GaugeBlock<STRESS> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            if STRESS {
                &["create:stressometer"]
            } else {
                &["create:speedometer"]
            },
        )
    }
}

impl<const STRESS: bool> BlockBehaviour for GaugeBlock<STRESS> {
    /// `getStateForPlacement`: on a shaft, with its dial to the player;
    /// else as a `DirectionalAxisKineticBlock`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked = args.direction.opposite();
        let placed_on = args.position.offset(clicked.to_offset());
        let (block, state) = args.world.get_block_and_state(&placed_on);
        if rotation(block, state.id).is_some_and(|it| it.has_shaft_towards(state.id, clicked)) {
            let default = args.block.default_state.id;
            let looking =
                args.player.get_entity().get_entity_facing_order()[0].to_block_direction();
            let look_positive = is_positive(looking);
            let horizontal = args
                .player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction();
            let (gauge_facing, along_first) = match clicked.to_axis() {
                Axis::X => (
                    if look_positive {
                        BlockDirection::North
                    } else {
                        BlockDirection::South
                    },
                    true,
                ),
                Axis::Y => (horizontal.opposite(), horizontal.to_axis() == Axis::X),
                Axis::Z => (
                    if look_positive {
                        BlockDirection::West
                    } else {
                        BlockDirection::East
                    },
                    false,
                ),
            };
            let next = with(args.block, default, "facing", direction_name(gauge_facing))
                .unwrap_or(default);
            return with(
                args.block,
                next,
                "axis_along_first",
                if along_first { "true" } else { "false" },
            )
            .unwrap_or(next);
        }
        directional_axis_kinetic_on(&args, true)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `getAnalogOutputSignal`: the dial, as a comparator reads it.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let entity = args.world.get_block_entity(args.position)?;
        let relay = entity.as_any().downcast_ref::<KineticBlockEntity>()?;
        Some(relay.comparator_output(args.state.id))
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        blocks::wrenched(&args)
    }

    fn is_pathfindable(
        &self,
        _state: &BlockState,
        _kind: crate::block::PathComputationType,
    ) -> bool {
        false
    }
}

/// `DirectionalAxisKineticBlock.getStateForPlacement`: facing away from the
/// way the player looks (towards it sneaking), with its axis where a shaft
/// beside it prefers. `along_first_first` is the block's own
/// `getAxisAlignmentForPlacement` for an upright facing.
pub(in crate::mods) fn directional_axis_kinetic_on(
    args: &OnPlaceArgs<'_>,
    along_first_first: bool,
) -> BlockStateId {
    let default = args.block.default_state.id;
    let entity = args.player.get_entity();
    let mut facing_dir = entity.get_entity_facing_order()[0]
        .to_block_direction()
        .opposite();
    if entity.is_sneaking() {
        facing_dir = facing_dir.opposite();
    }
    let prefers = |direction: BlockDirection| {
        let side = args.position.offset(direction.to_offset());
        let (block, state) = args.world.get_block_and_state(&side);
        rotation(block, state.id)
            .is_some_and(|it| it.has_shaft_towards(state.id, direction.opposite()))
    };
    let along_first = if facing_dir.is_horizontal() {
        // A shaft above or below turns the bar the other way.
        if prefers(BlockDirection::Up) || prefers(BlockDirection::Down) {
            facing_dir.to_axis() == Axis::X
        } else {
            facing_dir.to_axis() == Axis::Z
        }
    } else {
        let horizontal = entity
            .get_horizontal_facing()
            .to_block_direction()
            .to_axis();
        let mut preferred_side: Option<Axis> = None;
        for side in BlockDirection::all()
            .into_iter()
            .filter(BlockDirection::is_horizontal)
        {
            if !prefers(side) {
                continue;
            }
            if preferred_side.is_some_and(|axis| axis != side.to_axis()) {
                preferred_side = None;
                break;
            }
            preferred_side = Some(side.to_axis());
        }
        preferred_side.map_or_else(
            || (horizontal == Axis::X) == along_first_first,
            |axis| axis == Axis::X,
        )
    };
    let next = with(args.block, default, "facing", direction_name(facing_dir)).unwrap_or(default);
    with(
        args.block,
        next,
        "axis_along_first",
        if along_first { "true" } else { "false" },
    )
    .unwrap_or(next)
}

/// Create's `SequencedGearshiftBlock`: a gearshift that runs a programme of
/// turning, waiting and ending steps, one on every redstone pulse.
pub struct SequencedGearshiftBlock;

impl BlockMetadata for SequencedGearshiftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:sequenced_gearshift"])
    }
}

impl BlockBehaviour for SequencedGearshiftBlock {
    /// `getStateForPlacement`: the axis of the shafts beside it, or the way
    /// the player looks, upright or flat as that axis is.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let looking = args.player.get_entity().get_entity_facing_order()[0]
            .to_block_direction()
            .to_axis();
        let axis = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            blocks::preferred_axis(args.world, args.position).unwrap_or(looking)
        };
        let horizontal_axis = if axis == Axis::Y {
            args.player
                .get_entity()
                .get_horizontal_facing()
                .to_block_direction()
                .to_axis()
        } else {
            axis
        };
        let default = args.block.default_state.id;
        let next = with(
            args.block,
            default,
            "vertical",
            if axis == Axis::Y { "true" } else { "false" },
        )
        .unwrap_or(default);
        with(args.block, next, "axis", blocks::axis_name(horizontal_axis)).unwrap_or(next)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `neighborChanged`: one look a tick later, whatever the neighbours do.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if !args
            .world
            .is_block_tick_scheduled(args.position, args.block)
        {
            args.world
                .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
        }
    }

    /// `tick`: the block entity takes the new redstone.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let is_running =
            mods::state_prop(args.world.get_block_state_id(args.position), "state") != Some("0");
        let is_powered = block_receives_redstone_power(args.world, args.position);
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(relay) = entity.as_any().downcast_ref::<KineticBlockEntity>()
        {
            relay.sequencer_redstone_update(args.world, is_powered, is_running);
        }
    }

    /// `getAnalogOutputSignal`: the step it is on.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        mods::state_prop(args.state.id, "state").and_then(|step| step.parse().ok())
    }

    /// `useItemOn`: a wrench turns it, a shaft goes on its ends, and
    /// anything else opens its screen, so it places nothing.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            let state = args.world.get_block_state_id(args.position);
            let clicked = *args.hit.face;
            // `onWrenched`: from a side across its shaft it stands up or
            // lies down; from above its shaft turns.
            let next = if clicked.to_axis() != Axis::Y
                && axis_of_state(state) != Some(clicked.to_axis())
            {
                toggled(args.block, state, "vertical").unwrap_or(state)
            } else {
                state
            };
            let Some(rotated) = wrench::rotated(args.block, next, clicked) else {
                return BlockActionResult::PassToDefaultBlockAction;
            };
            if !wrench::lives(args.world, args.block, rotated, args.position) {
                return BlockActionResult::Pass;
            }
            let final_state = args
                .world
                .update_from_neighbor_shapes(rotated, args.position);
            return wrench::apply(args.world, args.block, args.position, state, final_state);
        }
        // A kinetic block's item goes on the shaft end that was clicked;
        // anything else opens the screen, which the client does itself.
        let state = args.world.get_block_state_id(args.position);
        if let Some(item_block) = pumpkin_data::Block::from_item_id(args.item_stack.item.id)
            && rotation(item_block, item_block.default_state.id).is_some()
            && let Some(own) = rotation(args.block, state)
            && own.has_shaft_towards(state, *args.hit.face)
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        BlockActionResult::Success
    }

    /// `shouldCheckWeakPower`.
    fn should_check_weak_power(&self, _state: &BlockState) -> bool {
        false
    }
}

/// `SequencedGearshiftScreen` offers five steps at most.
const MAX_INSTRUCTIONS: usize = 5;

/// Decodes `ConfigureSequencedGearshiftPacket`: the gearshift and its new
/// programme.
#[must_use]
pub(crate) fn decode_configure_sequencer(data: &[u8]) -> Option<(BlockPos, Vec<Instruction>)> {
    let pos = crate::mods::packets::read_block_pos(data, 0)?;
    let mut rest = &data[8..];
    let count = usize::try_from(VarInt::decode(&mut rest).ok()?.0).ok()?;
    if count > MAX_INSTRUCTIONS {
        return None;
    }
    let mut instructions = Vec::with_capacity(count);
    for _ in 0..count {
        let instruction = SequencerInstructions::from_ordinal(VarInt::decode(&mut rest).ok()?.0)?;
        let speed_modifier = SpeedModifier::from_ordinal(VarInt::decode(&mut rest).ok()?.0)?;
        let value = VarInt::decode(&mut rest).ok()?.0;
        instructions.push(Instruction::new(instruction, speed_modifier, value));
    }
    Some((pos, instructions))
}

/// `ConfigureSequencedGearshiftPacket.applySettings`: the programme is
/// replaced, and the gearshift starts over.
pub(crate) fn handle_configure_sequencer(player: &Arc<Player>, data: &[u8]) {
    let Some((pos, instructions)) = decode_configure_sequencer(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, CONFIGURE_REACH)
    {
        return;
    }
    let Some(entity) = world.get_block_entity(&pos) else {
        return;
    };
    let Some(relay) = entity
        .as_any()
        .downcast_ref::<KineticBlockEntity>()
        .filter(|relay| relay.relay_is(Relay::Sequencer))
    else {
        return;
    };
    relay.sequencer_run(&world, &entity, -1);
    relay.extra().sequencer.instructions = instructions;
    world.update_block_entity(&entity);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sequenced_gearshift_steps_its_programme_by_its_speed() {
        // A quarter turn at 16 RPM: 4.8 degrees a tick, so 90 degrees take
        // 19 ticks by `ceil`, and two more for the overshoot; from 10
        // degrees on, 17 and two more.
        let quarter_turn =
            Instruction::new(SequencerInstructions::TurnAngle, SpeedModifier::Forward, 90);
        assert_eq!(quarter_turn.duration(0.0, 16.0), 21);
        assert_eq!(quarter_turn.duration(10.0, 16.0), 19);
        assert!((quarter_turn.tick_progress(16.0) - 4.8).abs() < 1e-6);
        assert_eq!(quarter_turn.speed_value(), 1);
        // A fast forward turn moves an eighth of a block a tick at 32 RPM
        // turned twice as fast, so 8 blocks take 64 ticks and two more.
        let fast = Instruction::new(
            SequencerInstructions::TurnDistance,
            SpeedModifier::ForwardFast,
            8,
        );
        assert_eq!(fast.duration(0.0, 32.0), 66);
        assert_eq!(fast.speed_value(), 2);
        // A delay counts ticks, a wait never ends on its own, and the end
        // neither turns nor waits.
        let delay = Instruction::new(SequencerInstructions::Delay, SpeedModifier::Forward, 20);
        assert_eq!(delay.duration(5.0, 16.0), 15);
        assert_eq!(delay.tick_progress(16.0), 1.0);
        assert_eq!(delay.speed_value(), 0);
        let await_pulse = Instruction::new(SequencerInstructions::Await, SpeedModifier::Forward, 1);
        assert_eq!(await_pulse.duration(0.0, 16.0), -1);
        assert!(await_pulse.continues_on_pulse());
        assert!(!delay.continues_on_pulse());
    }

    #[test]
    fn instructions_keep_the_java_names_in_nbt() {
        let step = Instruction::new(SequencerInstructions::TurnAngle, SpeedModifier::Back, 45);
        let mut tag = NbtCompound::new();
        step.write(&mut tag);
        assert_eq!(tag.get_string("Type"), Some("TURN_ANGLE"));
        assert_eq!(tag.get_string("Modifier"), Some("BACK"));
        assert_eq!(tag.get_int("Value"), Some(45));
        assert_eq!(Instruction::read(&tag), step);
    }

    #[test]
    fn gauges_read_their_dial_from_java_curves() {
        // Under the medium speed the dial fills to 45%, at 15 RPM half of that.
        assert!((speed_dial_target(15.0) - 0.225).abs() < 1e-6);
        assert!((speed_dial_target(30.0) - 0.45).abs() < 1e-6);
        // At the fast speed it is at three quarters, and full past it.
        assert!((speed_dial_target(100.0) - 0.75).abs() < 1e-6);
        assert!((speed_dial_target(256.0) - 1.125).abs() < 1e-6);
        assert_eq!(speed_level_color(150.0), 0xff55ff);
        assert_eq!(speed_level_color(32.0), 0x0084ff);
        // A quarter white, as `Color.mixColors` blends it.
        assert_eq!(mix_colors(0x22ff22, 0xffffff, 0.25), 0x59ff59);
        // Signal 0 is 1:1, the strongest signal 2:1.
        assert_eq!(chain_modifier_for_signal(0), 1.0);
        assert_eq!(chain_modifier_for_signal(15), 2.0);
        assert_eq!(chain_modifier_for_signal(7), 1.5);
    }
}
