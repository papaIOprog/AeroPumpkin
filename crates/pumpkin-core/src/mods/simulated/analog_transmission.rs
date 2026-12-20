//! Simulated's analog transmission: a shaft with a cogwheel at its side that
//! turns at a ratio set by the redstone signal the block gets, 1:1 without a
//! signal and apart at 15.
//!
//! The shaft is the block's own kinetic cell; the cogwheel is a second cell
//! at the same place, keyed as `extra_position`, and the two turn each other
//! by what the block's `propagateRotationTo` says for the signal.
//! Ported from `S:content.blocks.analog_transmission` (Create: Aeronautics'
//! Simulated, MIT licensed) on Create's `ExtraKinetics`. `S:` is
//! `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::BlockId;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::best_neighbor_signal;
use crate::block::entities::BlockEntity;
use crate::block::{BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs};
use crate::mods::create::decoration::{bool_str, set_flag, set_props};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity, rotation};
use crate::mods::create::logistics::inventory::downcast_block_entity;
use crate::world::World;

/// The block, and the block entity type its clients name, Simulated's
/// `SIMPLE_BE`.
pub const ENTITY: &str = "simulated:simple";
const BLOCK: &str = "simulated:analog_transmission";

/// `getExtraKineticsSaveName`: the cogwheel cell's tag within the block's.
const COGWHEEL_TAG: &str = "ExtraCogwheel";

/// The signal at which the two cells stand apart.
const SIGNAL_APART: u8 = 15;

/// What the transmission remembers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransmissionData {
    /// `signal`: the best signal its neighbours give.
    signal: u8,
    /// `oversaturated`: the cogwheel side turns too fast for the shaft side.
    oversaturated: bool,
}

/// Simulated's `AnalogTransmissionBlockEntity`: the shaft side.
pub struct AnalogTransmissionBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<TransmissionData>,
    /// `extraWheel`.
    cogwheel: Arc<AnalogCogwheel>,
}

impl AnalogTransmissionBlockEntity {
    /// A fresh transmission at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(TransmissionData {
                signal: 0,
                oversaturated: false,
            }),
            cogwheel: Arc::new(AnalogCogwheel::new(kinetics::extra_position(&position))),
        }
    }

    pub(in crate::mods::simulated) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let transmission = Self::new(position);
        let mut data = transmission.lock();
        data.signal = u8::try_from(nbt.get_int("Signal").unwrap_or(0)).unwrap_or(0);
        data.oversaturated = nbt.get_bool("Oversaturated").unwrap_or(false);
        drop(data);
        *transmission.lock_kinetic() = kinetics::read_nbt(nbt);
        if let Some(cogwheel) = nbt.get_compound(COGWHEEL_TAG) {
            *transmission.cogwheel.lock_kinetic() = kinetics::read_nbt(cogwheel);
        }
        transmission
    }

    fn lock(&self) -> MutexGuard<'_, TransmissionData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The cogwheel, as the pass and the propagator see it.
    fn cogwheel_entity(&self) -> Arc<dyn BlockEntity> {
        Arc::clone(&self.cogwheel) as Arc<dyn BlockEntity>
    }

    /// `getRotationModifier`: how fast the cogwheel turns beside the shaft
    /// for a signal above none.
    const fn rotation_modifier(signal: u8) -> f32 {
        1.0 - (signal as f32 + 1.0) / 16.0
    }

    /// `propagateRotationTo`, from either of the block's cells to the other:
    /// the cogwheel turns by the modifier, the shaft by its inverse, and at
    /// 15 nothing passes.
    fn propagate_rotation_to(&self, to: &Arc<dyn BlockEntity>) -> f32 {
        // The cogwheel's `getTheoreticalSpeed`, read before the lock below.
        let cogwheel_speed = self.cogwheel.lock_kinetic().speed;
        let to_cogwheel = to
            .as_any()
            .downcast_ref::<AnalogCogwheel>()
            .is_some_and(|cogwheel| std::ptr::eq(cogwheel, Arc::as_ptr(&self.cogwheel)));
        let mut data = self.lock();
        let signal = data.signal;
        if signal == SIGNAL_APART {
            data.oversaturated = false;
            return 0.0;
        }
        if to_cogwheel {
            // Reduce speed.
            if data.oversaturated {
                return 0.0;
            }
            if signal == 0 {
                1.0
            } else {
                Self::rotation_modifier(signal)
            }
        } else {
            // Increase speed.
            let modifier = if signal == 0 {
                1.0
            } else {
                1.0 / Self::rotation_modifier(signal)
            };
            if cogwheel_speed.abs() * modifier > kinetics::MAX_ROTATION_SPEED {
                data.oversaturated = true;
                0.0
            } else {
                data.oversaturated = false;
                modifier
            }
        }
    }

    /// `tick`: a change of signal takes both cells off their networks and
    /// has them look for what turns them again, at the new ratio.
    fn tick(&self, world: &Arc<World>) {
        let signal = best_neighbor_signal(world, &self.position);
        if self.lock().signal != signal {
            self.lock().signal = signal;
            for cell in [&self.kinetic, &self.cogwheel.kinetic] {
                let mut data = cell
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                data.detach_first = true;
                data.update_speed = true;
            }
            let (block, state) = world.get_block_and_state(&self.position);
            if let Some(next) = set_flag(block, state.id, "powered", signal > 0) {
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            }
        }
        for (cell, position) in [
            (&self.kinetic, self.position),
            (&self.cogwheel.kinetic, self.cogwheel.position),
        ] {
            if kinetics::blocks::count_down(
                &mut cell
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                false,
            ) {
                world
                    .kinetics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .attend(position);
            }
        }
    }
}

fn transmission_at(
    world: &World,
    position: &BlockPos,
) -> Option<Arc<AnalogTransmissionBlockEntity>> {
    downcast_block_entity(&world.get_block_entity(position)?)
}

impl KineticEntity for AnalogTransmissionBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn extra_kinetics(&self) -> Option<Arc<dyn BlockEntity>> {
        Some(self.cogwheel_entity())
    }

    /// `shouldConnectExtraKinetics`.
    fn connects_extra(&self) -> bool {
        true
    }

    /// `propagateRotationTo`, for the block's own two cells; the cogwheel
    /// cell's impl answers from here too.
    fn propagate_to_extra(
        &self,
        _world: &Arc<World>,
        _entity: &Arc<dyn BlockEntity>,
        to: &Arc<dyn BlockEntity>,
    ) -> Option<f32> {
        Some(self.propagate_rotation_to(to))
    }
}

impl BlockEntity for AnalogTransmissionBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    /// `write`: the signal, the shaft's kinetics, and the cogwheel's under
    /// its own name.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock();
        nbt.put_int("Signal", i32::from(data.signal));
        nbt.put_bool("Oversaturated", data.oversaturated);
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
        let mut cogwheel = NbtCompound::new();
        kinetics::write_nbt(&self.cogwheel.lock_kinetic(), &mut cogwheel);
        nbt.put_compound(COGWHEEL_TAG, cogwheel);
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

    /// `remove`: the cogwheel goes with the shaft.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        kinetics::removed(world, &self.cogwheel_entity());
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `AnalogTransmissionCogwheel`: a small cogwheel about the
/// block's axis, the block's second kinetic cell at `extra_position`, and
/// never a block entity in the world.
pub struct AnalogCogwheel {
    position: BlockPos,
    kinetic: KineticCell,
}

impl AnalogCogwheel {
    fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
        }
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl KineticEntity for AnalogCogwheel {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `EXTRA_COGWHEEL_CONFIG`: a small cogwheel about the block's axis,
    /// with no shafts.
    fn cell_rotation(&self, state: pumpkin_data::BlockStateId) -> Option<rotation::Rotation> {
        rotation::axis_prop(state).map(|axis| rotation::Rotation {
            axis,
            shafts: rotation::Shafts::None,
            cog: rotation::Cog::Small,
        })
    }

    /// `shouldConnectExtraKinetics`: the block's two cells turn each other.
    fn connects_extra(&self) -> bool {
        true
    }

    /// `propagateRotationTo`: the shaft's, which knows the signal.
    fn propagate_to_extra(
        &self,
        world: &Arc<World>,
        _entity: &Arc<dyn BlockEntity>,
        to: &Arc<dyn BlockEntity>,
    ) -> Option<f32> {
        transmission_at(world, &kinetics::plain_position(&self.position))
            .map(|transmission| transmission.propagate_rotation_to(to))
    }
}

impl BlockEntity for AnalogCogwheel {
    /// The shaft ticks the cogwheel's countdown; the pass never finds it on
    /// its own.
    fn tick(&self, _world: &Arc<World>) {}

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let cogwheel = Self::new(position);
        *cogwheel.lock_kinetic() = kinetics::read_nbt(nbt);
        cogwheel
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

/// Simulated's `AnalogTransmissionBlock`.
pub struct AnalogTransmissionBlock;

impl BlockMetadata for AnalogTransmissionBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[BLOCK])
    }
}

impl BlockBehaviour for AnalogTransmissionBlock {
    /// `getStateForPlacement`: a `RotatedPillarKineticBlock`'s axis, powered
    /// as the neighbours have it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> pumpkin_data::BlockStateId {
        let state = kinetics::blocks::shaft_on(&args);
        let powered = best_neighbor_signal(args.world, args.position) > 0;
        set_props(args.block, state, &[("powered", bool_str(powered))])
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }
}
