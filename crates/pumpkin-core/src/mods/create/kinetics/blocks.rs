//! The kinetic blocks Pumpkin ports: shafts, cogwheels, clutches,
//! gearshifts, gearboxes and the creative motor, with their block
//! entities. `C:` is `com.simibubi.create.content.kinetics`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::belt::{BELT, BeltBlockEntity};
use super::breaking::{BreakingBlockEntity, DRILL, SAW, Tool};
use super::crusher::{
    CONTROLLER, CrushingWheelBlockEntity, CrushingWheelControllerBlockEntity, WHEEL,
};
use super::generators;
use super::machines;
use super::relays;
use super::rotation::{self, Cog, rotation};
use super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnScheduledTickArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The block entity types of the relays, as the clients name them.
pub const SIMPLE_KINETIC: &str = "create:simple_kinetic";
pub const ENCASED_SHAFT: &str = "create:encased_shaft";
pub const CLUTCH: &str = "create:clutch";
pub const GEARSHIFT: &str = "create:gearshift";
pub const GEARBOX: &str = "create:gearbox";
pub const MOTOR: &str = "create:motor";
pub const TURNTABLE: &str = "create:turntable";

/// `CStress.setCapacity` on the creative motor.
const MOTOR_CAPACITY: f32 = 16384.0;
/// `CreativeMotorBlockEntity.DEFAULT_SPEED` and `MAX_SPEED`.
const DEFAULT_MOTOR_SPEED: i32 = 16;
const MAX_MOTOR_SPEED: i32 = 256;

/// The block entity of a mod's kinetic type `kind` whose logic Pumpkin
/// runs, as a new one at `position`; `None` for any other type.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        MOTOR => Some(Arc::new(CreativeMotorBlockEntity::new(position))),
        DRILL => Some(Arc::new(BreakingBlockEntity::new(Tool::Drill, position))),
        SAW => Some(Arc::new(BreakingBlockEntity::new(
            Tool::Saw(Box::default()),
            position,
        ))),
        BELT => Some(Arc::new(BeltBlockEntity::new(position))),
        crate::mods::create::contraption::bearing::BEARING => Some(Arc::new(
            crate::mods::create::contraption::bearing::MechanicalBearingBlockEntity::new(position),
        )),
        crate::mods::create::contraption::bearing::WINDMILL_BEARING => Some(Arc::new(
            crate::mods::create::contraption::bearing::MechanicalBearingBlockEntity::new_windmill(
                position,
            ),
        )),
        crate::mods::create::contraption::clockwork::CLOCKWORK_BEARING => Some(Arc::new(
            crate::mods::create::contraption::clockwork::ClockworkBearingBlockEntity::new(position),
        )),
        crate::mods::create::contraption::propeller::WOODEN_PROPELLER
        | crate::mods::create::contraption::propeller::ANDESITE_PROPELLER
        | crate::mods::create::contraption::propeller::SMART_PROPELLER => {
            crate::mods::create::contraption::propeller::PropellerKind::of(kind).map(|kind| {
                Arc::new(
                    crate::mods::create::contraption::propeller::PropellerBlockEntity::new(
                        kind, position,
                    ),
                ) as Arc<dyn BlockEntity>
            })
        }
        crate::mods::create::contraption::propeller::PROPELLER_BEARING => Some(Arc::new(
            crate::mods::create::contraption::propeller::PropellerBearingBlockEntity::new(
                false, position,
            ),
        )),
        crate::mods::create::contraption::propeller::GYROSCOPIC_PROPELLER_BEARING => {
            Some(Arc::new(
                crate::mods::create::contraption::propeller::PropellerBearingBlockEntity::new(
                    true, position,
                ),
            ))
        }
        crate::mods::create::contraption::elevator::ELEVATOR_PULLEY => Some(Arc::new(
            crate::mods::create::contraption::elevator::ElevatorPulleyBlockEntity::new(position),
        )),
        crate::mods::create::contraption::elevator::ELEVATOR_CONTACT => Some(Arc::new(
            crate::mods::create::contraption::elevator::ElevatorContactBlockEntity::new(position),
        )),
        crate::mods::create::contraption::chassis::CHASSIS => Some(Arc::new(
            crate::mods::create::contraption::chassis::ChassisBlockEntity::new(position),
        )),
        WHEEL => Some(Arc::new(CrushingWheelBlockEntity::new(position))),
        CONTROLLER => Some(Arc::new(CrushingWheelControllerBlockEntity::new(position))),
        super::arm::MECHANICAL_ARM => Some(Arc::new(super::arm::ArmBlockEntity::new(position))),
        super::chain_conveyor::CHAIN_CONVEYOR => Some(Arc::new(
            super::chain_conveyor::ChainConveyorBlockEntity::new(position),
        )),
        kind => {
            if let Some(entity) =
                crate::mods::create::contraption::create_block_entity(kind, position)
                    .or_else(|| crate::mods::create::logistics::create_block_entity(kind, position))
                    .or_else(|| {
                        crate::mods::create::decoration::create_block_entity(kind, position)
                    })
                    .or_else(|| crate::mods::create::redstone::create_block_entity(kind, position))
                    .or_else(|| crate::mods::create::fluids::create_block_entity(kind, position))
                    .or_else(|| {
                        crate::mods::create::redstone_link::create_block_entity(kind, position)
                    })
                    .or_else(|| crate::mods::create::observers::create_block_entity(kind, position))
                    .or_else(|| crate::mods::create::displays::create_block_entity(kind, position))
                    .or_else(|| {
                        crate::mods::create::rails_bells::create_block_entity(kind, position)
                    })
                    .or_else(|| crate::mods::create::equipment::create_block_entity(kind, position))
                    .or_else(|| crate::mods::create::trains::create_block_entity(kind, position))
            {
                return Some(entity);
            }
            generators::create_block_entity(kind, position)
                .or_else(|| machines::create_block_entity(kind, position))
                .or_else(|| {
                    let (kind, relay_kind) = relay_of(kind)?;
                    Some(relay(kind, position, relay_kind))
                })
        }
    }
}

/// Which kind of relay the block entity of the type `kind` is, under its
/// own name; `None` for any other type.
#[must_use]
fn relay_of(kind: &str) -> Option<(&'static str, Relay)> {
    Some(match kind {
        SIMPLE_KINETIC => (SIMPLE_KINETIC, Relay::Plain),
        ENCASED_SHAFT => (ENCASED_SHAFT, Relay::Plain),
        CLUTCH => (CLUTCH, Relay::Clutch),
        GEARSHIFT => (GEARSHIFT, Relay::Gearshift),
        GEARBOX => (GEARBOX, Relay::Gearbox),
        TURNTABLE => (TURNTABLE, Relay::Plain),
        relays::ENCASED_COGWHEEL => (relays::ENCASED_COGWHEEL, Relay::Plain),
        relays::ENCASED_LARGE_COGWHEEL => (relays::ENCASED_LARGE_COGWHEEL, Relay::Plain),
        relays::ADJUSTABLE_CHAIN_GEARSHIFT => {
            (relays::ADJUSTABLE_CHAIN_GEARSHIFT, Relay::ChainGearshift)
        }
        relays::ROTATION_SPEED_CONTROLLER => {
            (relays::ROTATION_SPEED_CONTROLLER, Relay::SpeedController)
        }
        relays::SPEEDOMETER => (relays::SPEEDOMETER, Relay::SpeedGauge),
        relays::STRESSOMETER => (relays::STRESSOMETER, Relay::StressGauge),
        relays::SEQUENCED_GEARSHIFT => (relays::SEQUENCED_GEARSHIFT, Relay::Sequencer),
        crate::mods::simulated::directional_gearshift::ENTITY => (
            crate::mods::simulated::directional_gearshift::ENTITY,
            Relay::DirectionalGearshift,
        ),
        // Aeronautics' envelope-encased shafts are encased shafts under a
        // type name of their own, the same for all their colours.
        crate::mods::aeronautics::envelope::ENCASED_SHAFT_ENTITY => (
            crate::mods::aeronautics::envelope::ENCASED_SHAFT_ENTITY,
            Relay::Plain,
        ),
        _ => return None,
    })
}

/// The same from the NBT a chunk or a move kept of it.
#[must_use]
#[expect(clippy::too_many_lines)]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        MOTOR => Some(Arc::new(CreativeMotorBlockEntity::read(nbt, position))),
        DRILL => Some(Arc::new(BreakingBlockEntity::read(
            Tool::Drill,
            nbt,
            position,
        ))),
        SAW => Some(Arc::new(BreakingBlockEntity::read(
            Tool::Saw(Box::default()),
            nbt,
            position,
        ))),
        BELT => Some(Arc::new(BeltBlockEntity::read(nbt, position))),
        crate::mods::create::contraption::bearing::BEARING => Some(Arc::new(
            crate::mods::create::contraption::bearing::MechanicalBearingBlockEntity::from_nbt(
                nbt, position,
            ),
        )),
        crate::mods::create::contraption::bearing::WINDMILL_BEARING => Some(Arc::new(
            crate::mods::create::contraption::bearing::MechanicalBearingBlockEntity::read_windmill(
                nbt, position,
            ),
        )),
        crate::mods::create::contraption::clockwork::CLOCKWORK_BEARING => Some(Arc::new(
            crate::mods::create::contraption::clockwork::ClockworkBearingBlockEntity::read(
                nbt, position,
            ),
        )),
        crate::mods::create::contraption::propeller::WOODEN_PROPELLER
        | crate::mods::create::contraption::propeller::ANDESITE_PROPELLER
        | crate::mods::create::contraption::propeller::SMART_PROPELLER => {
            crate::mods::create::contraption::propeller::PropellerKind::of(kind).map(|kind| {
                Arc::new(
                    crate::mods::create::contraption::propeller::PropellerBlockEntity::read(
                        kind, nbt, position,
                    ),
                ) as Arc<dyn BlockEntity>
            })
        }
        crate::mods::create::contraption::propeller::PROPELLER_BEARING => Some(Arc::new(
            crate::mods::create::contraption::propeller::PropellerBearingBlockEntity::read(
                false, nbt, position,
            ),
        )),
        crate::mods::create::contraption::propeller::GYROSCOPIC_PROPELLER_BEARING => {
            Some(Arc::new(
                crate::mods::create::contraption::propeller::PropellerBearingBlockEntity::read(
                    true, nbt, position,
                ),
            ))
        }
        crate::mods::create::contraption::elevator::ELEVATOR_PULLEY => Some(Arc::new(
            crate::mods::create::contraption::elevator::ElevatorPulleyBlockEntity::read(
                nbt, position,
            ),
        )),
        crate::mods::create::contraption::elevator::ELEVATOR_CONTACT => Some(Arc::new(
            crate::mods::create::contraption::elevator::ElevatorContactBlockEntity::read(
                nbt, position,
            ),
        )),
        crate::mods::create::contraption::chassis::CHASSIS => Some(Arc::new(
            crate::mods::create::contraption::chassis::ChassisBlockEntity::from_nbt(nbt, position),
        )),
        WHEEL => Some(Arc::new(CrushingWheelBlockEntity::read(nbt, position))),
        CONTROLLER => Some(Arc::new(CrushingWheelControllerBlockEntity::read(
            nbt, position,
        ))),
        super::arm::MECHANICAL_ARM => {
            Some(Arc::new(super::arm::ArmBlockEntity::read(nbt, position)))
        }
        super::chain_conveyor::CHAIN_CONVEYOR => Some(Arc::new(
            super::chain_conveyor::ChainConveyorBlockEntity::read(nbt, position),
        )),
        kind => {
            if let Some(entity) =
                crate::mods::create::contraption::block_entity_from_nbt(kind, nbt, position)
                    .or_else(|| {
                        crate::mods::create::logistics::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::decoration::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::redstone::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::fluids::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::redstone_link::block_entity_from_nbt(
                            kind, nbt, position,
                        )
                    })
                    .or_else(|| {
                        crate::mods::create::observers::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::displays::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::rails_bells::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::equipment::block_entity_from_nbt(kind, nbt, position)
                    })
                    .or_else(|| {
                        crate::mods::create::trains::block_entity_from_nbt(kind, nbt, position)
                    })
            {
                return Some(entity);
            }
            generators::block_entity_from_nbt(kind, nbt, position)
                .or_else(|| machines::block_entity_from_nbt(kind, nbt, position))
                .or_else(|| {
                    let (kind, relay_kind) = relay_of(kind)?;
                    Some(relay_from_nbt(kind, nbt, position, relay_kind))
                })
        }
    }
}

fn relay(kind: &'static str, position: BlockPos, relay: Relay) -> Arc<dyn BlockEntity> {
    Arc::new(KineticBlockEntity::new(kind, position, relay))
}

fn relay_from_nbt(
    kind: &'static str,
    nbt: &NbtCompound,
    position: BlockPos,
    relay: Relay,
) -> Arc<dyn BlockEntity> {
    Arc::new(KineticBlockEntity::read(kind, nbt, position, relay))
}

/// Which kind of relay a [`KineticBlockEntity`] is: a plain shaft or
/// cogwheel, or one whose two halves may turn apart, or one with a setting
/// or a programme of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Relay {
    Plain,
    Clutch,
    Gearshift,
    Gearbox,
    /// `ChainGearshiftBlockEntity`: turned at a ratio the redstone sets.
    ChainGearshift,
    /// `SpeedControllerBlockEntity`: the large cog above turns at its speed.
    SpeedController,
    SpeedGauge,
    StressGauge,
    /// `SequencedGearshiftBlockEntity`: a programme of steps on redstone.
    Sequencer,
    /// Simulated's `DirectionalGearshiftBlockEntity`: its two sides choose
    /// whether the far half turns with the source or against it.
    DirectionalGearshift,
}

/// A shaft's, a cogwheel's or a relay's block entity: Create's
/// `KineticBlockEntity`, and for a relay its `DirectionalShaftHalvesBlockEntity`.
pub struct KineticBlockEntity {
    kind: &'static str,
    pub(super) position: BlockPos,
    pub(super) relay: Relay,
    kinetic: KineticCell,
    /// What the relays with a setting or a programme keep besides that.
    pub(super) extra: Mutex<relays::Extra>,
    bracket: Mutex<Option<BlockStateId>>,
    redraw_bracket: AtomicBool,
}

impl KineticBlockEntity {
    fn new(kind: &'static str, position: BlockPos, relay: Relay) -> Self {
        Self {
            kind,
            position,
            relay,
            kinetic: Mutex::new(KineticData::default()),
            extra: Mutex::new(relays::Extra::default()),
            bracket: Mutex::new(None),
            redraw_bracket: AtomicBool::new(false),
        }
    }

    fn read(kind: &'static str, nbt: &NbtCompound, position: BlockPos, relay: Relay) -> Self {
        let bracket = if kind == SIMPLE_KINETIC {
            nbt.get_compound("Bracket")
                .and_then(crate::mods::create::contraption::entity::nbt_to_block_state)
        } else {
            None
        };
        let entity = Self {
            kind,
            position,
            relay,
            kinetic: Mutex::new(kinetics::read_nbt(nbt)),
            extra: Mutex::new(relays::Extra::default()),
            bracket: Mutex::new(bracket),
            redraw_bracket: AtomicBool::new(false),
        };
        entity.read_extra(nbt);
        entity
    }

    fn write_data(&self, nbt: &mut NbtCompound, client_packet: bool) {
        kinetics::write_nbt(&self.lock(), nbt);
        self.write_extra(nbt);
        if self.kind == SIMPLE_KINETIC {
            if let Some(bracket) = *self
                .bracket
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                && let pumpkin_nbt::tag::NbtTag::Compound(comp) =
                    crate::mods::create::contraption::entity::block_state_to_nbt(bracket)
            {
                nbt.put_compound("Bracket", comp);
            }
            if client_packet && self.redraw_bracket.swap(false, Ordering::Relaxed) {
                nbt.put_bool("Redraw", true);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getSourceFacing`: the way from the block to what turns it.
    fn source_facing(&self, source: BlockPos) -> BlockDirection {
        rotation::nearest(source.0.sub(&self.position.0))
    }

    fn powered(&self, world: &Arc<World>) -> bool {
        mods::state_prop(world.get_block_state_id(&self.position), "powered") == Some("true")
    }
}

impl KineticEntity for KineticBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `DirectionalShaftHalvesBlockEntity`: the clutch, the gearshift, the
    /// gearbox and the sequenced gearshift.
    fn halves(&self) -> bool {
        matches!(
            self.relay,
            Relay::Clutch
                | Relay::Gearshift
                | Relay::Gearbox
                | Relay::Sequencer
                | Relay::DirectionalGearshift
        )
    }

    /// `GearboxBlockEntity` and `SplitShaftBlockEntity` as
    /// `RotationPropagator.getAxisModifier` has them.
    fn shaft_modifier(
        &self,
        world: &Arc<World>,
        entity: &Arc<dyn BlockEntity>,
        face: BlockDirection,
    ) -> f32 {
        let Some(source) = kinetics::data(entity).source else {
            return 1.0;
        };
        let source = self.source_facing(source);
        match self.relay {
            // The same way as the source, or against it; across from it,
            // the other way about.
            Relay::Gearbox => {
                if face.to_axis() == source.to_axis() {
                    if face == source { 1.0 } else { -1.0 }
                } else if along(face) == along(source) {
                    -1.0
                } else {
                    1.0
                }
            }
            // `ClutchBlockEntity`: powered, the far half stands still.
            Relay::Clutch => {
                if face != source && self.powered(world) {
                    0.0
                } else {
                    1.0
                }
            }
            // `GearshiftBlockEntity`: powered, the far half turns the other way.
            Relay::Gearshift => {
                if face != source && self.powered(world) {
                    -1.0
                } else {
                    1.0
                }
            }
            // `SequencedGearshiftBlockEntity`: the far half turns at the
            // step's speed.
            Relay::Sequencer => {
                if face == source {
                    1.0
                } else {
                    self.sequencer_modifier()
                }
            }
            // Simulated's `DirectionalGearshiftBlockEntity`: the half the
            // source turns passes it on, the far half by the sides' power.
            Relay::DirectionalGearshift => {
                if face == source {
                    1.0
                } else {
                    let state = world.get_block_state_id(&self.position);
                    let powered = |name: &str| mods::state_prop(state, name) == Some("true");
                    match (powered("left_powered"), powered("right_powered")) {
                        (true, false) => 1.0,
                        (false, true) => -1.0,
                        _ => 0.0,
                    }
                }
            }
            Relay::Plain
            | Relay::ChainGearshift
            | Relay::SpeedController
            | Relay::SpeedGauge
            | Relay::StressGauge => 1.0,
        }
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        if self.kind == TURNTABLE { 4.0 } else { 0.0 }
    }

    fn speed_changed(&self, world: &Arc<World>, previous: f32) {
        self.relay_speed_changed(world, previous);
    }

    fn network_updated(&self, world: &Arc<World>, entity: &Arc<dyn BlockEntity>) {
        self.relay_network_updated(world, entity);
    }

    /// `SequencedGearshiftBlockEntity.copySequenceContextFrom`: the
    /// sequencer keeps the sequence its own step set.
    fn copies_sequence(&self) -> bool {
        self.relay != Relay::Sequencer
    }
}

/// The bracket currently attached to a `KineticBlockEntity`, if any.
pub(in crate::mods::create) fn bracket_of(entity: &Arc<dyn BlockEntity>) -> Option<BlockStateId> {
    let kinetic = entity.as_any().downcast_ref::<KineticBlockEntity>()?;
    *kinetic
        .bracket
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Replaces the bracket on a `KineticBlockEntity`, returning `(changed, previous)`.
pub(in crate::mods::create) fn set_bracket(
    world: &Arc<World>,
    entity: &Arc<dyn BlockEntity>,
    bracket: Option<BlockStateId>,
) -> Option<(bool, Option<BlockStateId>)> {
    let kinetic = entity.as_any().downcast_ref::<KineticBlockEntity>()?;
    let mut slot = kinetic
        .bracket
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *slot == bracket {
        return Some((false, None));
    }
    let previous = std::mem::replace(&mut *slot, bracket);
    drop(slot);
    kinetic.redraw_bracket.store(true, Ordering::Relaxed);
    world.update_block_entity(entity);
    world.update_neighbors(&kinetic.position, None);
    Some((true, previous))
}

/// Which way a face points along its own axis.
pub(in crate::mods) fn along(face: BlockDirection) -> i32 {
    let offset = face.to_offset();
    match face.to_axis() {
        Axis::X => offset.x,
        Axis::Y => offset.y,
        Axis::Z => offset.z,
    }
}

/// `KineticBlockEntity.tick`'s own part, before the pass: the countdown to
/// the next validation; whether the pass has something to do for the
/// block.
pub(in crate::mods) const fn count_down(data: &mut KineticData, reactivated: bool) -> bool {
    let look = data.update_speed || data.unjoined || data.network_dirty || reactivated;
    data.validation_countdown -= 1;
    if data.validation_countdown <= 0 {
        data.validation_countdown = kinetics::VALIDATION_FREQUENCY;
        data.validate = true;
    }
    data.flicker_tally = data.flicker_tally.saturating_sub(1);
    look || data.validate
}

impl BlockEntity for KineticBlockEntity {
    /// `tick`: the relay's own part, then the pass looks at the block when
    /// it has something to do.
    fn tick(&self, world: &Arc<World>) {
        self.tick_relay(world);
        if count_down(&mut self.lock(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }

    /// `remove`: the block leaves its network, and what it turned looks
    /// elsewhere; any attached bracket drops as an item.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        if let Some(bracket) = *self
            .bracket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            && let Some(item) =
                pumpkin_data::item::Item::from_registry_key(Block::from_state_id(bracket).name)
        {
            world.drop_stack_at(
                position.to_centered_f64(),
                Vector3::new(0.0, 0.0, 0.0),
                ItemStack::new(1, item),
            );
        }
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt, false);
    }

    /// A plain one; the chunk's factory knows the kind.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(SIMPLE_KINETIC, nbt, position, Relay::Plain)
    }

    fn resource_location(&self) -> &'static str {
        self.kind
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_data(&mut nbt, true);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `CreativeMotorBlockEntity`: a generator whose speed is set on
/// its value box.
pub struct CreativeMotorBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    /// The scroll value, in RPM and signed.
    generated: Mutex<i32>,
    /// `reActivateSource`.
    re_activate: AtomicBool,
}

impl CreativeMotorBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            generated: Mutex::new(DEFAULT_MOTOR_SPEED),
            re_activate: AtomicBool::new(false),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let motor = Self::new(position);
        *motor
            .generated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("ScrollValue").unwrap_or(0);
        *motor
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        motor
    }

    /// `KineticScrollValueBehaviour.setValue`: the speed the motor is set to,
    /// kept to what it can do, and made again.
    pub fn set_generated(&self, world: &Arc<World>, value: i32) {
        if self.set_generated_value(value) {
            self.request_reactivation();
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }

    /// The speed itself, kept to what the motor can do; whether it changed.
    fn set_generated_value(&self, value: i32) -> bool {
        let value = value.clamp(-MAX_MOTOR_SPEED, MAX_MOTOR_SPEED);
        let mut generated = self
            .generated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = *generated != value;
        *generated = value;
        changed
    }

    /// `getValueSettings`: the row by the sign, and the size of the speed.
    fn settings(&self) -> (i32, i32) {
        let value = *self
            .generated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (i32::from(value >= 0), value.abs())
    }
}

impl KineticEntity for CreativeMotorBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn is_generator(&self) -> bool {
        true
    }

    /// `getGeneratedSpeed`: the scroll value, the sign following the way
    /// the motor faces.
    fn generated_speed(&self, world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = facing(state) else {
            return 0.0;
        };
        let value = *self
            .generated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) as f32;
        // `convertToDirection`.
        if along(facing) > 0 { value } else { -value }
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        MOTOR_CAPACITY
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }
}

impl BlockEntity for CreativeMotorBlockEntity {
    /// `GeneratingKineticBlockEntity.tick`'s own part: the pass looks at the
    /// motor when its speed is to be made again.
    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        let mut data = self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if count_down(&mut data, reactivated) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }

    /// `remove`: the motor leaves its network, and what it turned stops.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    /// `write`: the speed it is set to, and the kinetics'.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(
            &self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            nbt,
        );
        nbt.put_int(
            "ScrollValue",
            *self
                .generated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        MOTOR
    }

    fn get_position(&self) -> BlockPos {
        self.position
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

/// `RotatedPillarKineticBlock.getPreferredAxis`: the one axis the shafts
/// beside `position` lie on, when they all share one.
pub(in crate::mods) fn preferred_axis(world: &World, position: &BlockPos) -> Option<Axis> {
    let mut preferred: Option<Axis> = None;
    for direction in BlockDirection::all() {
        let side = position.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&side);
        if rotation(block, state.id)
            .is_some_and(|it| it.has_shaft_towards(state.id, direction.opposite()))
        {
            if preferred.is_some_and(|axis| axis != direction.to_axis()) {
                return None;
            }
            preferred = Some(direction.to_axis());
        }
    }
    preferred
}

/// `DirectionalKineticBlock.getStateForPlacement`: faces away from the one
/// shaft beside it (so its back shaft meets it); without one, faces towards
/// the player (`getNearestLookingDirection().getOpposite()`), or away when
/// sneaking.
pub(in crate::mods::create) fn directional_kinetic_on(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let sneaking = args.player.get_entity().is_sneaking();
    let facing = match preferred_facing(args.world, args.position) {
        Some(side) if !sneaking => side.opposite(),
        _ => {
            let nearest =
                args.player.get_entity().get_entity_facing_order()[0].to_block_direction();
            if sneaking {
                nearest
            } else {
                nearest.opposite()
            }
        }
    };
    with(
        args.block,
        args.block.default_state.id,
        "facing",
        direction_name(facing),
    )
    .unwrap_or(args.block.default_state.id)
}

/// `DirectionalKineticBlock.getPreferredFacing`: the one side the shafts
/// beside `position` face, when they all lie on one axis.
pub(in crate::mods) fn preferred_facing(
    world: &World,
    position: &BlockPos,
) -> Option<BlockDirection> {
    let mut preferred: Option<BlockDirection> = None;
    for direction in BlockDirection::all() {
        let side = position.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&side);
        if rotation(block, state.id)
            .is_some_and(|it| it.has_shaft_towards(state.id, direction.opposite()))
        {
            if preferred.is_some_and(|side| side.to_axis() != direction.to_axis()) {
                return None;
            }
            preferred = Some(direction);
        }
    }
    preferred
}

/// `HorizontalKineticBlock.getPreferredHorizontalFacing`: the one horizontal
/// side a shaft beside `position` faces, when all such shafts lie on one axis.
pub(in crate::mods::create) fn preferred_horizontal_facing(
    world: &World,
    position: &BlockPos,
) -> Option<BlockDirection> {
    let mut preferred: Option<BlockDirection> = None;
    for direction in [
        BlockDirection::North,
        BlockDirection::East,
        BlockDirection::South,
        BlockDirection::West,
    ] {
        let side = position.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&side);
        if rotation(block, state.id)
            .is_some_and(|it| it.has_shaft_towards(state.id, direction.opposite()))
        {
            if preferred.is_some_and(|side| side.to_axis() != direction.to_axis()) {
                return None;
            }
            preferred = Some(direction);
        }
    }
    preferred
}

pub(in crate::mods) const fn axis_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "x",
        Axis::Y => "y",
        Axis::Z => "z",
    }
}

/// The way a state's `powered` property says `powered`.
const fn powered_name(powered: bool) -> &'static str {
    if powered { "true" } else { "false" }
}

/// `RotatedPillarKineticBlock.getStateForPlacement`, as shafts and encased
/// shafts share it: the axis of the shafts beside the block, or the one
/// clicked when sneaking, or the way the player looks.
pub(crate) fn shaft_on(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let entity = args.player.get_entity();
    let axis = match preferred_axis(args.world, args.position) {
        Some(axis) if !entity.is_sneaking() => axis,
        Some(_) => args.direction.to_axis(),
        None => entity.get_entity_facing_order()[0]
            .to_block_direction()
            .to_axis(),
    };
    with(
        args.block,
        args.block.default_state.id,
        "axis",
        axis_name(axis),
    )
    .unwrap_or(args.block.default_state.id)
}

/// Create's `ShaftBlock`, and the encased shafts with it: a shaft along an axis.
pub struct ShaftBlock;

impl BlockMetadata for ShaftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "create",
            &[
                "create:shaft",
                "create:andesite_encased_shaft",
                "create:brass_encased_shaft",
                "create:metal_girder_encased_shaft",
            ],
        )
    }
}

impl BlockBehaviour for ShaftBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        shaft_on(&args)
    }

    /// The wrench turns it; `switchToBlockState` keeps its speed where the
    /// axis stays.
    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `ShaftBlock.useItemOn`: a casing encases the shaft, a wrench turns
    /// it, and a sneaking wrench takes an encased shaft's casing off.
    fn use_with_item(&self, mut args: UseWithItemArgs<'_>) -> BlockActionResult {
        if args.block.name == "create:shaft"
            && let Some(result) = relays::try_encase(&mut args)
        {
            return result;
        }
        if wrench::is_wrench(args.item_stack)
            && args.player.get_entity().is_sneaking()
            && matches!(
                args.block.name,
                "create:andesite_encased_shaft" | "create:brass_encased_shaft"
            )
        {
            return relays::unwrap_wrenched(&args);
        }
        wrenched(&args)
    }
}

/// Create's `CogWheelBlock.getStateForPlacement` by `getAxisForPlacement`:
/// the axis of the small cog it is placed against, or of the shafts beside
/// it, or the face clicked when sneaking.
/// Create's `CogWheelBlock.getStateForPlacement` by `getAxisForPlacement`:
/// for a large one on a rotation speed controller, across the controller's
/// shaft; else on the axis of the small cog it is placed against, or of the
/// shafts beside it, or the face clicked when sneaking.
fn cog_on(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let entity = args.player.get_entity();
    let axis = if entity.is_sneaking() {
        args.direction.to_axis()
    } else {
        let against = args.position.offset(args.direction.opposite().to_offset());
        let (block, state) = args.world.get_block_and_state(&against);
        let (below_block, below_state) = args.world.get_block_and_state(&args.position.down());
        let controller_below = rotation(below_block, below_state.id)
            .filter(|_| args.block.name == "create:large_cogwheel")
            .filter(|_| below_block.name == "create:rotation_speed_controller");
        controller_below
            .map(|below| {
                if below.axis == Axis::X {
                    Axis::Z
                } else {
                    Axis::X
                }
            })
            .or_else(|| {
                rotation(block, state.id)
                    .filter(|rotation| rotation.cog == Cog::Small)
                    .map(|rotation| rotation.axis)
            })
            .or_else(|| preferred_axis(args.world, args.position))
            .unwrap_or(args.direction.to_axis())
    };
    with(
        args.block,
        args.block.default_state.id,
        "axis",
        axis_name(axis),
    )
    .unwrap_or(args.block.default_state.id)
}

/// `CogWheelBlock.canSurvive` by `isValidCogwheelPosition`: no cogwheel may
/// sit beside this one off its axis, unless that one lies along the side.
pub(super) fn cogs_survive(args: &CanPlaceAtArgs<'_>) -> bool {
    let Some(world) = args.world else {
        return true;
    };
    let Some(own) = rotation(args.block, args.state.id) else {
        return true;
    };
    is_valid_cogwheel_position(world, *args.position, own.cog == Cog::Large, own.axis)
}

/// `CogWheelBlock.isValidCogwheelPosition`.
fn is_valid_cogwheel_position(world: &World, pos: BlockPos, large: bool, axis: Axis) -> bool {
    for direction in BlockDirection::all() {
        if direction.to_axis() == axis {
            continue;
        }
        let side = pos.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&side);
        let Some(other) = rotation(block, state.id) else {
            continue;
        };
        let along_side = other.axis == direction.to_axis();
        let clashes = other.cog == Cog::Large || (large && other.cog == Cog::Small);
        if !along_side && clashes {
            return false;
        }
    }
    true
}

/// Create's `CogWheelBlock`, small: a cogwheel along an axis.
pub struct CogWheelBlock;

impl BlockMetadata for CogWheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:cogwheel"])
    }
}

impl BlockBehaviour for CogWheelBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        cog_on(&args)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        cogs_survive(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `CogWheelBlock.useItemOn`: a casing encases the cogwheel, else the
    /// wrench turns it.
    fn use_with_item(&self, mut args: UseWithItemArgs<'_>) -> BlockActionResult {
        if let Some(result) = relays::try_encase(&mut args) {
            return result;
        }
        wrenched(&args)
    }
}

/// Create's large `CogWheelBlock`.
pub struct LargeCogWheelBlock;

impl BlockMetadata for LargeCogWheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:large_cogwheel"])
    }
}

impl BlockBehaviour for LargeCogWheelBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        cog_on(&args)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        cogs_survive(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `CogWheelBlock.useItemOn`: a casing encases the cogwheel, else the
    /// wrench turns it.
    fn use_with_item(&self, mut args: UseWithItemArgs<'_>) -> BlockActionResult {
        if let Some(result) = relays::try_encase(&mut args) {
            return result;
        }
        wrenched(&args)
    }
}

/// `DiagonalCogHelper.hitOnShaft`: whether `cursor` lies on the 6-voxel shaft
/// pole of a cogwheel along `axis`.
fn hit_on_shaft(axis: Axis, cursor: Vector3<f32>) -> bool {
    const LO: f32 = 5.0 / 16.0 - 0.001;
    const HI: f32 = 11.0 / 16.0 + 0.001;
    let in_pole = |v: f32| (LO..=HI).contains(&v);
    match axis {
        Axis::X => in_pole(cursor.y) && in_pole(cursor.z),
        Axis::Y => in_pole(cursor.x) && in_pole(cursor.z),
        Axis::Z => in_pole(cursor.x) && in_pole(cursor.y),
    }
}

/// `IPlacementHelper.orderedByDistance`: directions filtered by `keep`, sorted
/// closest to `cursor` (relative to block centre) first.
pub(in crate::mods) fn ordered_by_distance(
    cursor: Vector3<f32>,
    keep: impl Fn(BlockDirection) -> bool,
) -> Vec<BlockDirection> {
    let rel = Vector3::new(
        f64::from(cursor.x) - 0.5,
        f64::from(cursor.y) - 0.5,
        f64::from(cursor.z) - 0.5,
    );
    let mut dirs: Vec<(BlockDirection, f64)> = BlockDirection::all()
        .into_iter()
        .filter(|&d| keep(d))
        .map(|d| {
            let n = d.to_offset().to_f64();
            let diff = n - rel;
            (d, diff.length_squared())
        })
        .collect();
    dirs.sort_by(|a, b| a.1.total_cmp(&b.1));
    dirs.into_iter().map(|(d, _)| d).collect()
}

pub(in crate::mods) fn is_replaceable(world: &World, pos: BlockPos) -> bool {
    let (_, state) = world.get_block_and_state(&pos);
    state.is_air() || state.replaceable()
}

/// `CogwheelBlockItem.onItemUseFirst`'s target lookup on any cogwheel,
/// dedicated or built into another block: `LargeCogHelper`, `SmallCogHelper`
/// and `DiagonalCogHelper`; then `SpeedControllerBlock.useItemOn`'s, for a
/// large one held onto the controller.
fn cogwheel_helper_target(
    world: &World,
    location: BlockPos,
    cursor: Vector3<f32>,
    large_held: bool,
) -> Option<(BlockPos, Axis)> {
    let (clicked_block, clicked_state) = world.get_block_and_state(&location);
    let clicked = rotation(clicked_block, clicked_state.id)?;
    if clicked.cog == Cog::None {
        return None;
    }
    if hit_on_shaft(clicked.axis, cursor) {
        return None;
    }
    // `SmallCogHelper`: a small one on a small one, in line with it.
    if !large_held && clicked.cog == Cog::Small {
        for dir in ordered_by_distance(cursor, |d| d.to_axis() != clicked.axis) {
            let new_pos = location.offset(dir.to_offset());
            if is_valid_cogwheel_position(world, new_pos, false, clicked.axis)
                && is_replaceable(world, new_pos)
            {
                return Some((new_pos, clicked.axis));
            }
        }
        return None;
    }
    // `LargeCogHelper`: a large one on a large one, across it.
    if large_held && clicked.cog == Cog::Large {
        let side = *ordered_by_distance(cursor, |d| d.to_axis() == clicked.axis).first()?;
        for dir in ordered_by_distance(cursor, |d| d.to_axis() != clicked.axis) {
            let new_pos = location.offset(dir.to_offset()).offset(side.to_offset());
            if is_valid_cogwheel_position(world, new_pos, true, dir.to_axis())
                && is_replaceable(world, new_pos)
            {
                return Some((new_pos, dir.to_axis()));
            }
        }
        return None;
    }
    // `DiagonalCogHelper`: small on large or large on small, same axis, diagonal.
    let closest = *ordered_by_distance(cursor, |d| d.to_axis() != clicked.axis).first()?;
    for dir in ordered_by_distance(cursor, |d| {
        d.to_axis() != clicked.axis && d.to_axis() != closest.to_axis()
    }) {
        let new_pos = location.offset(dir.to_offset()).offset(closest.to_offset());
        if is_replaceable(world, new_pos)
            && is_valid_cogwheel_position(world, new_pos, large_held, clicked.axis)
        {
            return Some((new_pos, clicked.axis));
        }
    }
    None
}

/// `SpeedControllerBlock.PlacementHelper.getOffset`: a large cogwheel held
/// onto the controller goes on top of it, across its shaft.
fn large_cog_on_controller(world: &World, location: BlockPos) -> Option<(BlockPos, Axis)> {
    let (block, state) = world.get_block_and_state(&location);
    if block.name != "create:rotation_speed_controller" {
        return None;
    }
    let controller = rotation(block, state.id)?;
    let new_pos = location.up();
    let new_axis = if controller.axis == Axis::X {
        Axis::Z
    } else {
        Axis::X
    };
    (is_valid_cogwheel_position(world, new_pos, true, new_axis) && is_replaceable(world, new_pos))
        .then_some((new_pos, new_axis))
}

/// Create's `CogwheelBlockItem`: right-clicking an existing cogwheel places a
/// meshing cogwheel diagonally (large on small, small on large), inline
/// (small on small), or perpendicular (large on large).
pub struct CogwheelItem<const LARGE: bool>;

impl<const LARGE: bool> ItemMetadata for CogwheelItem<LARGE> {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items(
            "create",
            &[if LARGE {
                "create:large_cogwheel"
            } else {
                "create:cogwheel"
            }],
        )
    }
}

impl<const LARGE: bool> ItemBehaviour for CogwheelItem<LARGE> {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() || player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        let on_controller = || {
            LARGE
                .then(|| large_cog_on_controller(&world, location))
                .flatten()
        };
        let Some((new_pos, new_axis)) =
            cogwheel_helper_target(&world, location, cursor_pos, LARGE).or_else(on_controller)
        else {
            return BlockActionResult::Pass;
        };
        let Some(placed_block) = Block::from_item_id(item.item.id) else {
            return BlockActionResult::Pass;
        };
        let state = with(
            placed_block,
            placed_block.default_state.id,
            "axis",
            axis_name(new_axis),
        )
        .unwrap_or(placed_block.default_state.id);
        place_by_helper(&world, player, item, new_pos, state, Sound::BlockWoodPlace)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `IPlacementHelper.placeInWorld`: the block goes where a placement helper
/// pointed, with its sound, and one leaves the hand unless in creative.
pub(in crate::mods) fn place_by_helper(
    world: &Arc<World>,
    player: &Player,
    item: &mut ItemStack,
    new_pos: BlockPos,
    state: BlockStateId,
    sound: Sound,
) -> BlockActionResult {
    if !world.is_in_build_limit(new_pos) || world.is_in_spawn_protection(player, &new_pos) {
        return BlockActionResult::Pass;
    }
    for shape in BlockState::from_id(state).get_block_collision_shapes_at(&new_pos) {
        if !world.get_entities_at_box(&shape.at_pos(new_pos)).is_empty() {
            return BlockActionResult::Pass;
        }
    }
    world.set_block_state(&new_pos, state, BlockFlags::NOTIFY_ALL);
    kinetics::reset(world, &new_pos);
    world.play_sound_fine(
        sound,
        SoundCategory::Blocks,
        &new_pos.to_centered_f64(),
        1.0,
        0.8,
    );
    if player.gamemode.load() != GameMode::Creative {
        item.decrement(1);
    }
    BlockActionResult::Success
}

/// `CEquipment.placementAssistRange`.
pub(in crate::mods) const PLACEMENT_ASSIST_RANGE: i32 = 12;

/// Create's shaft item: a shaft in hand on a shaft goes on at the end of
/// its line, as `ShaftBlock.PlacementHelper` on `PoleHelper` has it.
pub struct ShaftItem;

impl ItemMetadata for ShaftItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &["create:shaft"])
    }
}

impl ItemBehaviour for ShaftItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        if !player.may_build() || player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        let Some((new_pos, state)) = shaft_helper_target(&world, location, cursor_pos) else {
            return BlockActionResult::Pass;
        };
        place_by_helper(&world, player, item, new_pos, state, Sound::BlockStonePlace)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Whether the block at `pos` is a shaft along `axis` (`PoleHelper.matchesAxis`).
fn is_shaft_along(world: &World, pos: &BlockPos, axis: Axis) -> bool {
    let (block, state) = world.get_block_and_state(pos);
    block.name == "create:shaft" && rotation(block, state.id).is_some_and(|it| it.axis == axis)
}

/// `PoleHelper.getOffset`: of the two ways along the shaft's axis, the one
/// the click is nearer comes first; the new shaft goes past the shafts in a
/// row that way, within range.
fn shaft_helper_target(
    world: &World,
    location: BlockPos,
    cursor: Vector3<f32>,
) -> Option<(BlockPos, BlockStateId)> {
    let (block, state) = world.get_block_and_state(&location);
    if block.name != "create:shaft" {
        return None;
    }
    let axis = rotation(block, state.id)?.axis;
    let shaft = Block::from_registry_key("create:shaft")?;
    let new_state = with(shaft, shaft.default_state.id, "axis", axis_name(axis))?;
    for direction in ordered_by_distance(cursor, |d| d.to_axis() == axis) {
        let mut check = location.offset(direction.to_offset());
        let mut poles = 0;
        while is_shaft_along(world, &check, axis) {
            poles += 1;
            check = check.offset(direction.to_offset());
        }
        if poles >= PLACEMENT_ASSIST_RANGE {
            continue;
        }
        let mut new_pos = location;
        for _ in 0..=poles {
            new_pos = new_pos.offset(direction.to_offset());
        }
        if is_replaceable(world, new_pos) {
            return Some((new_pos, new_state));
        }
    }
    None
}

/// `GearshiftBlock.getStateForPlacement`: a shaft's placement, powered as
/// the neighbours have it.
fn relay_on(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let state = shaft_on(args);
    let powered = block_receives_redstone_power(args.world, args.position);
    with(args.block, state, "powered", powered_name(powered)).unwrap_or(state)
}

/// `ClutchBlock` and `GearshiftBlock` as `neighborChanged` has them:
/// `POWERED` follows the neighbours, and what the block turns is settled
/// anew; a gearshift at once, to turn again a tick on, a clutch only when
/// it was powered.
fn relay_powered(args: &OnNeighborUpdateArgs<'_>, clutch: bool) {
    let state = args.world.get_block_state_id(args.position);
    let powered = mods::state_prop(state, "powered") == Some("true");
    let now = block_receives_redstone_power(args.world, args.position);
    if powered == now {
        return;
    }
    let Some(next) = with(args.block, state, "powered", powered_name(now)) else {
        return;
    };
    if clutch {
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        kinetics::detach_for_a_moment(args.world, args.position, args.block, powered);
    } else {
        kinetics::detach_for_a_moment(args.world, args.position, args.block, true);
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
    }
}

/// Create's `ClutchBlock`: a shaft whose halves redstone pulls apart.
pub struct ClutchBlock;

impl BlockMetadata for ClutchBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:clutch"])
    }
}

impl BlockBehaviour for ClutchBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        relay_on(&args)
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        relay_powered(&args, true);
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        wrenched(&args)
    }
}

/// Create's `GearshiftBlock`: a shaft whose far half redstone turns the
/// other way.
pub struct GearshiftBlock;

impl BlockMetadata for GearshiftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:gearshift"])
    }
}

impl BlockBehaviour for GearshiftBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        relay_on(&args)
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        relay_powered(&args, false);
    }

    /// `GearshiftBlock.tick`: the block looks again for what turns it.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        kinetics::attach(args.world, args.position);
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        wrenched(&args)
    }
}

/// Create's `GearboxBlock`: shafts off its axis that turn against each other.
pub struct GearboxBlock;

impl BlockMetadata for GearboxBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:gearbox"])
    }
}

impl BlockBehaviour for GearboxBlock {
    /// Placed upright.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        with(args.block, args.block.default_state.id, "axis", "y")
            .unwrap_or(args.block.default_state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        wrenched(&args)
    }
}

/// Create's `CreativeMotorBlock`: a generator whose shaft is on its face.
pub struct CreativeMotorBlock;

impl BlockMetadata for CreativeMotorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:creative_motor"])
    }
}

impl BlockBehaviour for CreativeMotorBlock {
    /// `CreativeMotorBlock.getStateForPlacement`: its front IS the shaft, so
    /// it faces the preferred shaft directly, else `super.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let sneaking = args.player.get_entity().is_sneaking();
        if !sneaking && let Some(side) = preferred_facing(args.world, args.position) {
            return with(
                args.block,
                args.block.default_state.id,
                "facing",
                direction_name(side),
            )
            .unwrap_or(args.block.default_state.id);
        }
        directional_kinetic_on(&args)
    }

    /// `KineticScrollValueBehaviour.setValueSettings`: the value box sets the
    /// motor's speed, and its first row the way it turns.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(motor) = entity.as_any().downcast_ref::<CreativeMotorBlockEntity>() else {
            return;
        };
        let value = args.settings.value.max(1);
        if (args.settings.row, args.settings.value) != motor.settings() {
            feedback_sound(args.world, args.position);
        }
        motor.set_generated(
            args.world,
            if args.settings.row == 0 {
                -value
            } else {
                value
            },
        );
    }

    /// The wrench turns it the way a `WrenchableDirectionalBlock`'s
    /// `getRotatedBlockState` goes.
    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        wrenched(&args)
    }
}

/// The wrench on a kinetic block: `IWrenchable.onWrenched`, which switches
/// the block's state the way `switchToBlockState` has it.
pub(super) fn wrenched(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if wrench::is_wrench(args.item_stack) {
        wrench::use_on(args)
    } else {
        BlockActionResult::PassToDefaultBlockAction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_keeps_its_kinetics_in_nbt() {
        let position = BlockPos::new(10, 64, -7);
        let gearbox = KineticBlockEntity::new(GEARBOX, position, Relay::Gearbox);
        let mut data = gearbox.lock();
        data.speed = 16.0;
        data.source = Some(position.up());
        data.network = Some(position.as_long());
        data.capacity = 16384.0;
        data.stress = 4.0;
        data.network_size = 3;
        data.update_speed = false;
        drop(data);
        let mut nbt = NbtCompound::new();
        gearbox.write_nbt(&mut nbt);
        assert_eq!(nbt.get_float("Speed"), Some(16.0));
        assert_eq!(nbt.get_int_array("Source"), Some(&[10, 65, -7][..]));
        assert_eq!(
            nbt.get_compound("Network")
                .map(|network| network.get_long("Id")),
            Some(Some(position.as_long()))
        );
        let read = kinetics::read_nbt(&nbt);
        assert_eq!(read.speed, 16.0);
        assert_eq!(read.source, Some(position.up()));
        assert_eq!(read.network, Some(position.as_long()));
        assert_eq!(read.network_size, 3);
        assert!(read.unjoined);
        // A motor keeps the speed it is set to.
        let motor = CreativeMotorBlockEntity::new(position);
        assert!(motor.set_generated_value(-64));
        let mut nbt = NbtCompound::new();
        motor.write_nbt(&mut nbt);
        assert_eq!(nbt.get_int("ScrollValue"), Some(-64));
        let read = CreativeMotorBlockEntity::read(&nbt, position);
        assert_eq!(read.settings(), (0, 64));
        // Beyond what it can do, a speed is kept to the limit.
        motor.set_generated_value(1000);
        assert_eq!(motor.settings(), (1, MAX_MOTOR_SPEED));
    }

    #[test]
    fn cogwheel_helper_picks_shaft_and_diagonal_directions() {
        // Centre of a Y-axis cogwheel is its 6-voxel shaft; edge is not.
        assert!(hit_on_shaft(Axis::Y, Vector3::new(0.5, 0.2, 0.5)));
        assert!(!hit_on_shaft(Axis::Y, Vector3::new(0.9, 0.5, 0.85)));
        // Clicking the south-east corner of a Y-axis cogwheel picks East and South first.
        let dirs = ordered_by_distance(Vector3::new(0.95, 0.5, 0.8), |d| d.to_axis() != Axis::Y);
        assert_eq!(dirs[0], BlockDirection::East);
        assert_eq!(dirs[1], BlockDirection::South);
    }
}
