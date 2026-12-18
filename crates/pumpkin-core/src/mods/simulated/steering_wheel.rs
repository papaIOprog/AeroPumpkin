//! Simulated's steering wheel: a wheel turned by hand, by the drag of the
//! view while it is held.
//!
//! The wheel turns the shaft under it by the angle it has turned, up to a
//! limit, and gives its angle to comparators. The client owns the drag and
//! sends the angle it settles on; the server turns the wheel there at
//! 16 RPM, turning the shaft with it.
//! Ported from `S:content.blocks.steering_wheel` (Create: Aeronautics'
//! Simulated, MIT licensed) on Create's `GeneratingKineticBlockEntity`.
//! `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::tag::Taggable;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, FacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnPlaceArgs, PlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::kinetics::blocks::count_down;
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequenceContext, SequencerInstructions,
    convert_to_angular,
};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::packets::read_block_pos;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;

/// The wheel's block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:steering_wheel";

/// `SteeringWheelPacket` (`simulated:steering_wheel_update`): the drag goes
/// on, or has ended.
pub const UPDATE: &str = "simulated:steering_wheel_update";

/// `SteeringWheelBlockEntity.RPM`: how fast the wheel turns to its angle.
const RPM: f32 = 16.0;

/// `SimStress.setCapacity(16.0)`.
const CAPACITY: f32 = 16.0;

/// `SteeringWheelScrollValueBehaviour.between(1, 360)`, and `angleInput.value`.
const ANGLE_MIN: i32 = 1;
const ANGLE_MAX: i32 = 360;
const DEFAULT_ANGLE_INPUT: i32 = 180;

/// `SteeringWheelPacket.handle`: `canInteractWithBlock(pos, 4)`.
const HOLD_REACH_BUFFER: f64 = 4.0;

/// `Mth.clamp(compound.getFloat("Angle"), -360, 360)`.
const ANGLE_BOUND: f32 = 360.0;

/// The block a registry key names, with or without the `minecraft:` the
/// generated data leaves off vanilla names.
fn block_of(key: &str) -> Option<&'static Block> {
    Block::from_registry_key(key).or_else(|| {
        key.strip_prefix("minecraft:")
            .and_then(Block::from_registry_key)
    })
}

/// `SteeringWheelBlockEntity.material`: the wheel's rim, as a block.
const DEFAULT_MATERIAL: &str = "minecraft:spruce_planks";

const fn flag(flag: bool) -> &'static str {
    if flag { "true" } else { "false" }
}

/// Whether the way a wheel faces is north or west, which with the side it is
/// on decides which way its shaft turns.
fn north_or_west(state: BlockStateId) -> bool {
    matches!(
        facing(state),
        Some(BlockDirection::North | BlockDirection::West)
    )
}

/// Whether the wheel stands on the floor (`on_floor`).
fn on_floor(state: BlockStateId) -> bool {
    mods::state_prop(state, "on_floor") == Some("true")
}

/// What the wheel remembers: where it stands, where it is going, and how
/// long it will be turning.
struct WheelData {
    angle: f32,
    target_angle: f32,
    target_angle_to_update: f32,
    /// `held`, as the packets set it; the client is told.
    held: bool,
    /// `inUse`: the ticks left of the turn to the target.
    in_use: i32,
    /// `sequencedAngleLimit`: the angle left to turn.
    sequenced_angle_limit: f64,
    logical_speed: f32,
    generated_speed: f32,
    /// The angle limit, `ScrollValue`.
    angle_input: i32,
    /// `Material`.
    material: BlockStateId,
}

impl Default for WheelData {
    fn default() -> Self {
        Self {
            angle: 0.0,
            target_angle: 0.0,
            target_angle_to_update: 0.0,
            held: false,
            in_use: 0,
            sequenced_angle_limit: 0.0,
            logical_speed: 0.0,
            generated_speed: 0.0,
            angle_input: DEFAULT_ANGLE_INPUT,
            material: block_of(DEFAULT_MATERIAL)
                .map_or(BlockStateId::default(), |block| block.default_state.id),
        }
    }
}

/// Simulated's `SteeringWheelBlock`, a `HorizontalDirectionalBlock` with a
/// shaft below it on the floor and above it on the ceiling.
pub struct SteeringWheelBlock;

impl BlockMetadata for SteeringWheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:steering_wheel"])
    }
}

impl BlockBehaviour for SteeringWheelBlock {
    /// `getStateForPlacement`: on the floor when the player clicked the top
    /// of a block or looks down, else on the ceiling; facing the player.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let order = args.player.get_entity().get_entity_facing_order();
        let floor = match args.direction.opposite() {
            BlockDirection::Up => true,
            BlockDirection::Down => false,
            // `args.direction` is the way to the block clicked, so the
            // player looked along it.
            _ => order
                .iter()
                .map(FacingExt::to_block_direction)
                .find(|direction| !BlockDirection::is_horizontal(direction))
                .is_some_and(|direction| direction == BlockDirection::Down),
        };
        let facing = order
            .iter()
            .map(FacingExt::to_block_direction)
            .find(BlockDirection::is_horizontal)
            .map_or(BlockDirection::South, |direction| direction.opposite());
        mods::state_with(
            args.block,
            &[
                ("facing", direction_name(facing)),
                ("on_floor", flag(floor)),
                ("waterlogged", flag(args.replacing.water_source())),
            ],
        )
        .map_or(args.block.default_state.id, |state| state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: planks in hand become the wheel's rim; the wrench turns
    /// it; a sneaking player's use passes.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if crate::mods::create::wrench::is_wrench(args.item_stack) {
            return crate::mods::create::wrench::use_on(&args);
        }
        let Some(wheel) = wheel_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        // `isMaterialValid`: a plank block, not the one it already is.
        let Some(block) = block_of(args.item_stack.item.registry_key()) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if !crate::mods::aeronautics::heater::item_in_tag(args.item_stack, "minecraft:planks")
            || wheel.lock().material == block.default_state.id
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        wheel.lock().material = block.default_state.id;
        wheel.sync(args.world);
        crate::mods::create::kinetics::relays::destroy_particles(
            args.world,
            args.position,
            block.default_state.id,
        );
        BlockActionResult::SuccessServer
    }

    /// `ScrollValueBehaviour.setValue`: the angle limit, 1 to 360.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(wheel) = wheel_at(args.world, args.position) else {
            return;
        };
        wheel.lock().angle_input = args.settings.value.clamp(ANGLE_MIN, ANGLE_MAX);
        feedback_sound(args.world, args.position);
        wheel.sync(args.world);
    }

    /// `getAnalogOutputSignalFrom`: 15 on the way it faces while it is held;
    /// on its clockwise or counter-clockwise side, the angle by the limit.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let Some(wheel) = wheel_at(args.world, args.position) else {
            return Some(0);
        };
        let data = wheel.lock();
        let Some(facing) = facing(args.state.id) else {
            return Some(0);
        };
        if facing == args.direction {
            return Some(u8::from(data.held) * 15);
        }
        if data.angle.abs() < 0.99 {
            return Some(0);
        }
        let limit = data.angle_input as f32;
        let frac = (data.target_angle_to_update / limit).clamp(-1.0, 1.0);
        let sign = if matches!(facing, BlockDirection::East | BlockDirection::South) {
            -1
        } else {
            1
        };
        let scaled = if frac < 0.0 {
            (frac * 15.0).floor()
        } else {
            (frac * 15.0).ceil()
        };
        let value = (scaled * sign as f32) as i32;
        let axis = pumpkin_data::block_properties::Axis::Y;
        let counter_clockwise = facing
            .clockwise_around(axis)
            .clockwise_around(axis)
            .clockwise_around(axis);
        if facing.clockwise_around(axis) == args.direction && value > 0 {
            Some(u8::try_from(value).unwrap_or(15))
        } else if counter_clockwise == args.direction && value < 0 {
            Some(u8::try_from(-value).unwrap_or(15))
        } else {
            Some(0)
        }
    }
}

/// The wheel at `position`.
fn wheel_at(world: &World, position: &BlockPos) -> Option<Arc<SteeringWheelBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// Simulated's `SteeringWheelBlockEntity`, a `GeneratingKineticBlockEntity`.
pub struct SteeringWheelBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<WheelData>,
    /// `reActivateSource`.
    re_activate: AtomicBool,
}

impl SteeringWheelBlockEntity {
    /// A fresh wheel at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(WheelData::default()),
            re_activate: AtomicBool::new(false),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let wheel = Self::new(position);
        let mut data = wheel.lock();
        data.angle_input = nbt
            .get_int("ScrollValue")
            .unwrap_or(DEFAULT_ANGLE_INPUT)
            .clamp(ANGLE_MIN, ANGLE_MAX);
        data.angle = nbt
            .get_float("Angle")
            .unwrap_or(0.0)
            .clamp(-ANGLE_BOUND, ANGLE_BOUND);
        let target = nbt
            .get_float("TargetAngle")
            .unwrap_or(0.0)
            .clamp(-ANGLE_BOUND, ANGLE_BOUND);
        data.target_angle_to_update = nbt
            .get_float("TargetAngleToUpdate")
            .unwrap_or(target)
            .clamp(-ANGLE_BOUND, ANGLE_BOUND);
        if let Some(material) = nbt.get_compound("Material")
            && let Some(material) =
                crate::mods::create::contraption::entity::nbt_to_block_state(material)
            && !material.to_state().is_air()
        {
            data.material = material;
        }
        drop(data);
        *wheel
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        wheel
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WheelData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `notifyUpdate`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `updateGeneratedRotation`.
    fn update_generated_rotation(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            kinetics::update_generated_rotation(world, &entity);
        }
    }

    /// `updateTargetAngle`: the wheel turns to `absolute_target`, up to its
    /// limit, at `RPM`, for as many ticks as that takes; the shaft under it
    /// turns with it, the other way round by the way the wheel faces and
    /// the side it is on.
    fn update_target_angle(&self, world: &Arc<World>, absolute_target: f32) {
        let limit = self.lock().angle_input as f32;
        let absolute_target = absolute_target.clamp(-limit, limit);
        let mut data = self.lock();
        if data.target_angle == absolute_target {
            return;
        }
        data.target_angle = absolute_target;
        let relative_angle = absolute_target - data.angle;
        if relative_angle.abs() < 0.001 && data.in_use <= 0 {
            data.generated_speed = 0.0;
            drop(data);
            self.update_generated_rotation(world);
            return;
        }
        let rotation_speed = RPM * relative_angle.signum();
        if rotation_speed == 0.0 {
            return;
        }
        let relative_value = relative_angle / rotation_speed;
        if relative_value <= 0.0 && data.in_use <= 0 {
            data.generated_speed = 0.0;
            drop(data);
            self.update_generated_rotation(world);
            return;
        }
        let degrees_per_tick = convert_to_angular(rotation_speed);
        data.in_use = (relative_angle / degrees_per_tick).ceil() as i32 + 2;
        data.sequenced_angle_limit = f64::from(relative_angle.abs());
        data.logical_speed = rotation_speed;
        let state = world.get_block_state_id(&self.position);
        data.generated_speed = if north_or_west(state) == on_floor(state) {
            -data.logical_speed
        } else {
            data.logical_speed
        };
        drop(data);
        // `sequenceContext`: what a bearing under the wheel turns by.
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sequence = Some(SequenceContext {
            instruction: SequencerInstructions::TurnAngle,
            relative_value: f64::from(relative_value),
        });
        self.update_generated_rotation(world);
    }

    /// `integrateAngle`: the angle the wheel turned this tick, at the speed
    /// the network gives.
    fn integrate_angle(data: &mut WheelData, speed: f32) {
        let mut angular_speed = if speed == 0.0 || data.logical_speed == 0.0 {
            0.0
        } else {
            convert_to_angular(data.logical_speed)
        };
        if data.sequenced_angle_limit >= 0.0 {
            angular_speed = angular_speed.clamp(
                -data.sequenced_angle_limit as f32,
                data.sequenced_angle_limit as f32,
            );
            data.sequenced_angle_limit =
                (data.sequenced_angle_limit - f64::from(angular_speed.abs())).max(0.0);
        }
        data.angle += angular_speed;
    }

    /// `write`: the angles and the rim; `Held` only to the client.
    fn write(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        let data = self.lock();
        nbt.put_int("ScrollValue", data.angle_input);
        nbt.put_float("Angle", data.angle);
        nbt.put_float("TargetAngle", data.target_angle);
        if data.target_angle_to_update != data.target_angle {
            nbt.put_float("TargetAngleToUpdate", data.target_angle_to_update);
        }
        if client_packet {
            nbt.put_bool("Held", data.held);
        }
        if let NbtTag::Compound(material) =
            crate::mods::create::contraption::entity::block_state_to_nbt(data.material)
        {
            nbt.put_compound("Material", material);
        }
    }

    /// `startHolding` / `stopHolding`.
    fn set_held(&self, world: &Arc<World>, held: bool) {
        self.lock().held = held;
        self.sync(world);
    }
}

impl KineticEntity for SteeringWheelBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `getGeneratedSpeed`: 0 once the wheel has come to its angle.
    fn generated_speed(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        let data = self.lock();
        if data.in_use == 0 {
            0.0
        } else {
            data.generated_speed
        }
    }

    fn is_generator(&self) -> bool {
        true
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        CAPACITY
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }

    /// `copySequenceContextFrom`: the wheel keeps the turn it set itself.
    fn copies_sequence(&self) -> bool {
        false
    }
}

impl BlockEntity for SteeringWheelBlockEntity {
    /// `tick`: the wheel turns the angle it has left, and when that is done
    /// the shaft stops; otherwise it follows the target again.
    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.take_reactivation();
        let attend = {
            let mut data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            count_down(&mut data, reactivated)
        };
        if attend {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        // The kinetic pass takes the wheel's data after its kinetic cell.
        let speed = kinetics::cell_speed(&self.kinetic);
        let (generated, in_use, target) = {
            let data = self.lock();
            (
                data.generated_speed,
                data.in_use,
                data.target_angle_to_update,
            )
        };
        if generated != 0.0 {
            let mut data = self.lock();
            Self::integrate_angle(&mut data, speed);
        }
        if in_use > 0 {
            let done = {
                let mut data = self.lock();
                data.in_use -= 1;
                let done = data.in_use == 0;
                if done {
                    data.generated_speed = 0.0;
                }
                done
            };
            if done {
                self.kinetic
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .sequence = None;
                self.update_generated_rotation(world);
            }
        } else {
            self.update_target_angle(world, target);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write(nbt, false);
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

    /// `getUpdateTag`: the client draws the wheel by the angle, and the
    /// hand on it.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write(&mut nbt, true);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `SteeringWheelPacket` (`simulated:steering_wheel_update`): whether the
/// drag has ended, the angle, and the wheel. A player within their reach and
/// a little more of the wheel sets where it goes.
pub fn update(player: &Arc<Player>, data: &[u8]) {
    let (Some(stop), Some(target), Some(position)) = (
        data.first().map(|byte| *byte != 0),
        data.get(1..5)
            .and_then(|bytes| bytes.try_into().ok())
            .map(f32::from_be_bytes),
        read_block_pos(data, 5),
    ) else {
        return;
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position())
        || !player.can_interact_with_block_at(&position, HOLD_REACH_BUFFER)
    {
        return;
    }
    let Some(wheel) = wheel_at(&world, &position) else {
        return;
    };
    let limit = wheel.lock().angle_input as f32;
    wheel.lock().target_angle_to_update = target.clamp(-limit, limit);
    wheel.set_held(&world, !stop);
}
