//! Create's mechanical bearing.
//!
//! Turned by its network, `MechanicalBearingBlockEntity` takes the
//! contraption in front of it into a sub-level and turns it about the way it
//! faces, until the network stops and the contraption is placed again. `C:`
//! is `com.simibubi.create.content.contraptions.bearing`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::FacingExt;
use pumpkin_data::block_properties::Axis;
use pumpkin_data::{BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;
use crate::world::sublevel::DisassemblyStart;

pub const BEARING: &str = "create:mechanical_bearing";
/// Ticks a stopped bearing asks again for its contraption to be placed
/// before it lets go of it.
const PLACE_RETRIES: u32 = 20;

/// `IControlContraption.RotationMode`, as the scroll option's index: what
/// the bearing does with its contraption when the network stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RotationMode {
    /// `ROTATE_PLACE`: the contraption is placed wherever it stopped.
    #[default]
    RotatePlace,
    /// `ROTATE_PLACE_RETURNED`: placed only back at the angle it was
    /// assembled at.
    RotatePlaceReturned,
    /// `ROTATE_NEVER_PLACE`: never placed; the bearing keeps hold of it.
    RotateNeverPlace,
}

impl RotationMode {
    const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::RotatePlaceReturned,
            2 => Self::RotateNeverPlace,
            _ => Self::RotatePlace,
        }
    }

    const fn index(self) -> i32 {
        match self {
            Self::RotatePlace => 0,
            Self::RotatePlaceReturned => 1,
            Self::RotateNeverPlace => 2,
        }
    }
}

/// `MechanicalBearingBlockEntity`.
pub struct MechanicalBearingBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    /// `angle`, in degrees, as the sub-level it turns has it.
    angle: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    mode: Mutex<RotationMode>,
    /// `movedContraption`: the sub-level turned while running.
    contraption: Mutex<Option<u32>>,
    /// `lastException`, as its message.
    last_exception: Mutex<Option<String>>,
    /// Ticks in a row a stopped bearing has been refused its contraption's
    /// placing.
    refused: AtomicU32,
}

impl MechanicalBearingBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            angle: Mutex::new(0.0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            mode: Mutex::new(RotationMode::RotatePlace),
            contraption: Mutex::new(None),
            last_exception: Mutex::new(None),
            refused: AtomicU32::new(0),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let bearing = Self::new(position);
        *bearing
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        *bearing
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("Angle").unwrap_or(0.0);
        *bearing
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            RotationMode::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
        // Sub-levels are not saved: a bearing that ran when the world was
        // has nothing left to turn.
        bearing
    }

    fn angle(&self) -> f32 {
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `isRunning`.
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn mode(&self) -> RotationMode {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn contraption(&self) -> Option<u32> {
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn facing(&self, world: &Arc<World>) -> Option<BlockDirection> {
        super::facing_of(world.get_block_state_id(&self.position))
    }

    /// `getAngularSpeed`: the speed turned by `convertToAngular`, which
    /// makes `3/10` degrees a tick of an RPM, as radians a second; nothing
    /// while the network gives none or the block is over-stressed.
    fn radians_per_second(&self, world: &Arc<World>) -> f32 {
        kinetics::data_at(world, &self.position).map_or(0.0, |data| {
            if data.over_stressed {
                0.0
            } else {
                data.speed * 3.0 / 10.0 * std::f32::consts::PI / 180.0 * 20.0
            }
        })
    }

    /// `isNearInitialAngle`.
    const fn near_initial_angle(angle: f32) -> bool {
        angle.abs() < 22.5 || angle.abs() > 337.5
    }

    /// `assemble`: the contraption in front of the bearing becomes a
    /// sub-level turning about the centre of the block it is anchored at.
    fn assemble(&self, world: &Arc<World>) {
        let Some(facing) = self.facing(world) else {
            return;
        };
        let anchor = self.position.offset(facing.to_offset());
        let pivot = anchor.0.to_f64() + Vector3::new(0.5, 0.5, 0.5);
        let assembled =
            super::gather::search(world, anchor.0, self.position.0).and_then(|gathered| {
                gathered.map_or(Ok(None), |gathered| {
                    world
                        .assemble_contraption(&gathered.blocks, gathered.glue, pivot)
                        .map(Some)
                })
            });
        let exception = match assembled {
            // Turned from the pose it was assembled in, about the bearing's
            // axis through the anchor's centre.
            Ok(Some(id)) => {
                world.spin_sublevel(id, axis_vector(facing.to_axis()), 0.0);
                *self
                    .contraption
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
                None
            }
            Ok(None) => None,
            Err(message) => Some(message),
        };
        let failed = exception.is_some() || self.contraption().is_none();
        *self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = exception;
        if failed {
            self.tell(world);
            return;
        }
        play_named_sound(
            world,
            "create:contraption_assemble",
            pumpkin_data::sound::SoundCategory::Blocks,
            &self.position.0.to_f64(),
            1.0,
            1.0,
            None,
        );
        self.running.store(true, Ordering::Relaxed);
        self.refused.store(0, Ordering::Relaxed);
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        self.tell(world);
    }

    /// `disassemble`: the contraption is placed where it stopped. Whether
    /// it is being placed: a sub-level the host cannot place just yet, still
    /// moving or over no ground, is asked again on later ticks, and after
    /// [`PLACE_RETRIES`] of those let go as a sub-level of its own.
    fn disassemble(&self, world: &Arc<World>) -> bool {
        let Some(id) = self.contraption() else {
            if self.running() {
                self.running.store(false, Ordering::Relaxed);
                self.tell(world);
            }
            return true;
        };
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        let sound = Some(self.position.0.to_f64());
        match world.disassemble_sublevel(id, sound) {
            Ok(DisassemblyStart::Started) => {}
            Ok(DisassemblyStart::Waiting(held)) => {
                world.disassemble_after_loading(id, sound, held, || {});
            }
            Err(error) => {
                if self.refused.fetch_add(1, Ordering::Relaxed) + 1 < PLACE_RETRIES {
                    return false;
                }
                // Nowhere to place it: the contraption stays a sub-level of
                // its own.
                tracing::warn!(
                    "bearing at {:?}: its contraption stays assembled: {error}",
                    self.position
                );
            }
        }
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        play_named_sound(
            world,
            "create:contraption_disassemble",
            pumpkin_data::sound::SoundCategory::Blocks,
            &self.position.0.to_f64(),
            1.0,
            1.0,
            None,
        );
        self.running.store(false, Ordering::Relaxed);
        self.assemble_next_tick.store(false, Ordering::Relaxed);
        self.tell(world);
        true
    }

    /// `sendData`: the clients hear the bearing's state.
    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

/// The bearing's axis as the unit vector the physics turns about.
const fn axis_vector(axis: Axis) -> [f32; 3] {
    match axis {
        Axis::X => [1.0, 0.0, 0.0],
        Axis::Y => [0.0, 1.0, 0.0],
        Axis::Z => [0.0, 0.0, 1.0],
    }
}

/// The bearing at `position`, if there is one.
fn bearing_at(world: &Arc<World>, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    world.get_block_entity(position).filter(|entity| {
        entity
            .as_any()
            .downcast_ref::<MechanicalBearingBlockEntity>()
            .is_some()
    })
}

fn bearing_of(entity: &Arc<dyn BlockEntity>) -> Option<&MechanicalBearingBlockEntity> {
    entity.as_any().downcast_ref()
}

impl KineticEntity for MechanicalBearingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `onSpeedChanged`: the bearing assembles or disassembles next tick,
    /// as its speed now says.
    fn speed_changed(&self, _world: &Arc<World>, _previous: f32) {
        self.assemble_next_tick.store(true, Ordering::Relaxed);
    }
}

impl BlockEntity for MechanicalBearingBlockEntity {
    /// `MechanicalBearingBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        let attend = {
            let mut data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics::blocks::count_down(&mut data, false)
        };
        if attend {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let stopped = kinetics::data_at(world, &self.position)
            .is_none_or(|data| data.speed == 0.0 || data.over_stressed);
        // `assembleNextTick`: the speed changed since the last tick.
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) && !self.running() && !stopped {
            self.assemble(world);
        }
        if !self.running() {
            return;
        }
        if stopped {
            let can_disassemble = self.mode() == RotationMode::RotatePlace
                || (Self::near_initial_angle(self.angle())
                    && self.mode() == RotationMode::RotatePlaceReturned);
            if (can_disassemble || self.contraption().is_none()) && self.disassemble(world) {
                return;
            }
        }
        let Some(id) = self.contraption() else {
            return;
        };
        // The network's speed turns the contraption, and its angle follows.
        if !world.set_sublevel_spin_speed(id, self.radians_per_second(world)) {
            // Gone, as a removed sub-level is: nothing left to turn.
            self.disassemble(world);
            return;
        }
        if let Some(spin) = world.sublevel_spin(id) {
            *self
                .angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = spin.angle.to_degrees();
        }
    }

    /// `remove`: a bearing taken away places its contraption.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disassemble(world);
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    /// `write`: `Running`, `Angle` and the movement mode, then the kinetics'.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Running", self.running());
        nbt.put_float("Angle", self.angle());
        nbt.put_int("ScrollValue", self.mode().index());
        kinetics::write_nbt(
            &self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            nbt,
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        BEARING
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

/// Create's `MechanicalBearingBlock`.
pub struct MechanicalBearingBlock;

impl BlockMetadata for MechanicalBearingBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[BEARING])
    }
}

impl BlockBehaviour for MechanicalBearingBlock {
    /// `DirectionalKineticBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let sneaking = entity.is_sneaking();
        let facing = match kinetics::blocks::preferred_facing(args.world, args.position) {
            Some(side) if !sneaking => side,
            _ => {
                let nearest = entity.get_entity_facing_order()[0].to_block_direction();
                if sneaking {
                    nearest
                } else {
                    nearest.opposite()
                }
            }
        };
        pumpkin_data::mods::state_with(args.block, &[("facing", super::direction_name(facing))])
            .unwrap_or(args.block.default_state)
            .id
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: an empty hand assembles a still bearing and disassembles
    /// a running one; the wrench turns it, which places its contraption.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            let result = wrench::use_on(&args);
            if result == BlockActionResult::Success
                && let Some(bearing) = bearing_at(args.world, args.position)
                && let Some(bearing) = bearing_of(&bearing)
            {
                bearing.disassemble(args.world);
            }
            return result;
        }
        if !args.player.may_build()
            || args.player.get_entity().is_sneaking()
            || !args.item_stack.is_empty()
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(bearing) = bearing_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(bearing) = bearing_of(&bearing) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if bearing.running() {
            bearing.disassemble(args.world);
        } else {
            bearing.assemble_next_tick.store(true, Ordering::Relaxed);
        }
        BlockActionResult::Success
    }

    /// `ScrollOptionBehaviour<RotationMode>`: the value box sets the
    /// movement mode.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(bearing) = bearing_at(args.world, args.position) else {
            return;
        };
        let Some(bearing) = bearing_of(&bearing) else {
            return;
        };
        let mode = RotationMode::from_index(args.settings.value.clamp(0, 2));
        if bearing.mode() != mode {
            feedback_sound(args.world, args.position);
            *bearing
                .mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
            bearing.tell(args.world);
        }
    }
}
