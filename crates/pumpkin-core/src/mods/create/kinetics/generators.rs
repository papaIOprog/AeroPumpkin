//! Create's generators that the world or the hand turns: the hand crank
//! and the valve handles, and the water wheels. `C:` is
//! `com.simibubi.create.content.kinetics`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::blocks::{self, count_down};
use super::rotation;
use super::{
    self as kinetics, KineticCell, KineticData, KineticEntity, SequenceContext,
    SequencerInstructions,
};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, BrokenArgs, CanPlaceAtArgs, GetStateForNeighborUpdateArgs,
    NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs, OnShortInteractArgs,
    OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::contraption::entity::{block_state_to_nbt, nbt_to_block_state};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The block entity type of the hand crank, as the clients name it.
pub const HAND_CRANK: &str = "create:hand_crank";
/// The same of every valve handle.
pub const VALVE_HANDLE: &str = "create:valve_handle";
/// The same of the water wheel.
pub const WATER_WHEEL: &str = "create:water_wheel";
/// The same of the large water wheel.
pub const LARGE_WATER_WHEEL: &str = "create:large_water_wheel";

/// `HandCrankBlock.getRotationSpeed`.
const CRANK_SPEED: i32 = 32;
/// `CStress.setCapacity(8.0)` on the hand crank and the valve handles.
const CRANK_CAPACITY: f32 = 8.0;
/// `CKinetics.crankHungerMultiplier`.
const CRANK_HUNGER_MULTIPLIER: f32 = 0.01;
/// `HandCrankBlockEntity.inUse` after a turn.
const CRANK_USE_TICKS: i32 = 10;
/// `ValveHandleBlockEntity.angleInput`: between -180 and 180, 45 by default.
const VALVE_DEFAULT_ANGLE: i32 = 45;
/// `ValveHandleBlockEntity.cooldown` after a turn.
const VALVE_COOLDOWN: i32 = 4;
/// `CStress.setCapacity` on the water wheel and the large one.
const WATER_WHEEL_CAPACITY: f32 = 32.0;
const LARGE_WATER_WHEEL_CAPACITY: f32 = 128.0;
/// `WaterWheelBlockEntity.getGeneratedSpeed`: a full flow turns 8 RPM.
const WATER_WHEEL_SPEED: f32 = 8.0;
/// `WaterWheelBlockEntity.setLazyTickRate`.
const WATER_WHEEL_LAZY_RATE: u32 = 60;
/// `Mth`'s height of a fluid block above a drop, as `getFlow` sees it.
const FLOW_DROP_HEIGHT: f32 = 0.888_888_9;

/// `DyeColor`'s names, in the enum's order.
const DYE_COLOURS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

/// Every valve handle, the copper one first, then the dyed ones.
pub const VALVE_HANDLES: [&str; 17] = [
    "create:copper_valve_handle",
    "create:white_valve_handle",
    "create:orange_valve_handle",
    "create:magenta_valve_handle",
    "create:light_blue_valve_handle",
    "create:yellow_valve_handle",
    "create:lime_valve_handle",
    "create:pink_valve_handle",
    "create:gray_valve_handle",
    "create:light_gray_valve_handle",
    "create:cyan_valve_handle",
    "create:purple_valve_handle",
    "create:blue_valve_handle",
    "create:brown_valve_handle",
    "create:green_valve_handle",
    "create:red_valve_handle",
    "create:black_valve_handle",
];

/// `HandCrankBlockEntity` and `ValveHandleBlockEntity`: a generator that
/// turns for a while after it was used.
pub struct CrankBlockEntity {
    position: BlockPos,
    valve: bool,
    kinetic: KineticCell,
    /// `inUse`.
    in_use: AtomicI32,
    /// `backwards`.
    backwards: AtomicBool,
    /// `angleInput`.
    angle: AtomicI32,
    cooldown: AtomicI32,
    /// `startAngle`, `targetAngle`, `totalUseTicks`.
    start_angle: AtomicI32,
    target_angle: AtomicI32,
    total_use_ticks: AtomicI32,
    /// `reActivateSource`.
    re_activate: AtomicBool,
}

impl CrankBlockEntity {
    #[must_use]
    pub fn new(valve: bool, position: BlockPos) -> Self {
        Self {
            position,
            valve,
            kinetic: Mutex::new(KineticData::default()),
            in_use: AtomicI32::new(0),
            backwards: AtomicBool::new(false),
            angle: AtomicI32::new(if valve { VALVE_DEFAULT_ANGLE } else { 0 }),
            cooldown: AtomicI32::new(0),
            start_angle: AtomicI32::new(0),
            target_angle: AtomicI32::new(0),
            total_use_ticks: AtomicI32::new(0),
            re_activate: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(valve: bool, nbt: &NbtCompound, position: BlockPos) -> Self {
        let crank = Self::new(valve, position);
        *crank
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        crank
            .in_use
            .store(nbt.get_int("InUse").unwrap_or(0), Ordering::Relaxed);
        crank.backwards.store(
            nbt.get_bool("Backwards").unwrap_or(false),
            Ordering::Relaxed,
        );
        if valve {
            crank.angle.store(
                nbt.get_int("ScrollValue").unwrap_or(VALVE_DEFAULT_ANGLE),
                Ordering::Relaxed,
            );
            crank
                .total_use_ticks
                .store(nbt.get_int("TotalUseTicks").unwrap_or(0), Ordering::Relaxed);
            crank
                .start_angle
                .store(nbt.get_int("StartAngle").unwrap_or(0), Ordering::Relaxed);
            crank
                .target_angle
                .store(nbt.get_int("TargetAngle").unwrap_or(0), Ordering::Relaxed);
        }
        crank
    }

    /// `convertToDirection`.
    fn generated_towards(speed: i32, facing: BlockDirection) -> f32 {
        let offset = facing.to_offset();
        let positive = match facing.to_axis() {
            Axis::X => offset.x > 0,
            Axis::Y => offset.y > 0,
            Axis::Z => offset.z > 0,
        };
        if positive {
            speed as f32
        } else {
            -speed as f32
        }
    }

    /// `clockwise`.
    fn clockwise(&self) -> bool {
        let backwards = self.backwards.load(Ordering::Relaxed);
        if self.valve {
            (self.angle.load(Ordering::Relaxed) < 0) ^ backwards
        } else {
            backwards
        }
    }

    fn attend(&self, world: &Arc<World>) {
        world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attend(self.position);
    }

    /// `turn`: the block turns `CRANK_USE_TICKS` ticks, backwards with `back`.
    pub fn turn(&self, world: &Arc<World>, back: bool) {
        let update = self.speed_now(world) == 0.0 || back != self.backwards.load(Ordering::Relaxed);
        self.in_use.store(CRANK_USE_TICKS, Ordering::Relaxed);
        self.backwards.store(back, Ordering::Relaxed);
        if update {
            self.re_activate.store(true, Ordering::Relaxed);
            self.attend(world);
        }
        self.tell(world);
    }

    /// `ValveHandleBlockEntity.activate`: the handle turns by its angle.
    pub fn activate(&self, world: &Arc<World>, sneak: bool) -> bool {
        if !self.valve {
            return false;
        }
        let Some(entity) = world.get_block_entity(&self.position) else {
            return false;
        };
        if kinetics::theoretical_speed(&entity).unwrap_or(0.0) != 0.0
            || self.in_use.load(Ordering::Relaxed) > 0
            || self.cooldown.load(Ordering::Relaxed) > 0
        {
            return false;
        }
        let value = self.angle.load(Ordering::Relaxed);
        let (in_use, start_angle, target_angle, target) = valve_turn(value);
        self.in_use.store(in_use, Ordering::Relaxed);
        self.start_angle.store(start_angle, Ordering::Relaxed);
        self.target_angle.store(target_angle, Ordering::Relaxed);
        self.total_use_ticks.store(in_use, Ordering::Relaxed);
        self.backwards.store(sneak, Ordering::Relaxed);
        kinetics::edit(&entity, |data| {
            data.sequence = SequenceContext::from_gearshift(
                SequencerInstructions::TurnAngle,
                CRANK_SPEED as f32,
                target,
            );
        });
        self.re_activate.store(true, Ordering::Relaxed);
        self.attend(world);
        self.cooldown.store(VALVE_COOLDOWN, Ordering::Relaxed);
        self.tell(world);
        true
    }

    /// `getValueSettings` of the handle's angle.
    fn settings(&self) -> (i32, i32) {
        let value = self.angle.load(Ordering::Relaxed);
        (i32::from(value >= 0), value.abs())
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    fn write_data(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(
            &self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            nbt,
        );
        nbt.put_int("InUse", self.in_use.load(Ordering::Relaxed));
        nbt.put_bool("Backwards", self.backwards.load(Ordering::Relaxed));
        if self.valve {
            nbt.put_int("ScrollValue", self.angle.load(Ordering::Relaxed));
            nbt.put_int(
                "TotalUseTicks",
                self.total_use_ticks.load(Ordering::Relaxed),
            );
            nbt.put_int("StartAngle", self.start_angle.load(Ordering::Relaxed));
            nbt.put_int("TargetAngle", self.target_angle.load(Ordering::Relaxed));
        }
    }

    /// `getGeneratedSpeed`: 32 RPM while in use, the way it was turned.
    fn speed_now(&self, world: &Arc<World>) -> f32 {
        let Some(facing) = facing(world.get_block_state_id(&self.position)) else {
            return 0.0;
        };
        let speed = if self.in_use.load(Ordering::Relaxed) == 0 {
            0
        } else if self.clockwise() {
            -CRANK_SPEED
        } else {
            CRANK_SPEED
        };
        Self::generated_towards(speed, facing)
    }

    /// `HandCrankBlockEntity.getGeneratedSpeed`.
    pub fn in_use(&self) -> bool {
        self.in_use.load(Ordering::Relaxed) > 0
    }
}

impl KineticEntity for CrankBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn is_generator(&self) -> bool {
        true
    }

    fn generated_speed(&self, world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        self.speed_now(world)
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        CRANK_CAPACITY
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }

    /// `copySequenceContextFrom`: the valve handle keeps the turn it set.
    fn copies_sequence(&self) -> bool {
        !self.valve
    }
}

impl BlockEntity for CrankBlockEntity {
    /// `tick`: the use runs out, and the handle's cooldown with it.
    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        let attend = count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            reactivated,
        );
        let mut ran_out = false;
        let in_use = self.in_use.load(Ordering::Relaxed);
        if in_use > 0 {
            let left = in_use - 1;
            self.in_use.store(left, Ordering::Relaxed);
            if left == 0 {
                ran_out = true;
                self.re_activate.store(true, Ordering::Relaxed);
            }
        } else if self.cooldown.load(Ordering::Relaxed) > 0 {
            self.cooldown.fetch_sub(1, Ordering::Relaxed);
        }
        if attend || ran_out {
            self.attend(world);
        }
        if ran_out && let Some(entity) = world.get_block_entity(&self.position) {
            kinetics::edit(&entity, |data| data.sequence = None);
            self.tell(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(false, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        if self.valve { VALVE_HANDLE } else { HAND_CRANK }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_data(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The crank or valve handle behind `entity`.
fn crank_of(entity: &Arc<dyn BlockEntity>) -> Option<&CrankBlockEntity> {
    entity.as_any().downcast_ref()
}

/// `ValveHandleBlock.clicked`: a dye recolours the handle, anything else
/// turns it.
fn valve_clicked(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    held: &ItemStack,
) -> bool {
    if player.may_build()
        && let Some(color) = dye_color(held)
        && let Some(next) = Block::from_registry_key(&format!("create:{color}_valve_handle"))
    {
        let state = world.get_block_state_id(position);
        let next = mods::state_with(
            next,
            &mods::state_props(state)
                .iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
        )
        .map_or(next.default_state.id, |state| state.id);
        world.set_block_state(position, next, BlockFlags::NOTIFY_ALL);
        return true;
    }
    let Some(entity) = world.get_block_entity(position) else {
        return true;
    };
    let Some(crank) = crank_of(&entity) else {
        return true;
    };
    crank.activate(world, player.get_entity().is_sneaking());
    true
}

/// `DyeColor.getColor(stack)`: the dye's colour.
fn dye_color(stack: &ItemStack) -> Option<&'static str> {
    DYE_COLOURS
        .iter()
        .copied()
        .find(|color| is_item(stack, &format!("minecraft:{color}_dye")))
}

/// Create's `HandCrankBlock`, and its `ValveHandleBlock`: a handle that
/// turns the block behind it for a while when used.
pub struct CrankBlock<const VALVE: bool>;

impl<const VALVE: bool> BlockMetadata for CrankBlock<VALVE> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", if VALVE { &VALVE_HANDLES } else { &[HAND_CRANK] })
    }
}

impl<const VALVE: bool> BlockBehaviour for CrankBlock<VALVE> {
    /// `getStateForPlacement`: as a `DirectionalKineticBlock`, facing the
    /// block it is placed on; sneaking, the way the block was clicked.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let preferred = blocks::preferred_facing(args.world, args.position);
        let entity = args.player.get_entity();
        let facing_dir = match preferred {
            Some(side) if !entity.is_sneaking() => side.opposite(),
            _ => args.direction.opposite(),
        };
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing_dir),
        )
        .unwrap_or(args.block.default_state.id)
    }

    /// `canSurvive`: the block behind it has a collision shape.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.world
            .is_some_and(|world| crank_survives(world, args.position, args.state.id))
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `neighborChanged`: without a block behind it, the crank breaks.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if !crank_survives(
            args.world,
            args.position,
            args.world.get_block_state_id(args.position),
        ) {
            args.world
                .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if args.player.is_spectator() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let sneaking = args.player.get_entity().is_sneaking();
        if VALVE {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            // A sneaking wrench is left to the item, as neither is wrenchable.
            if wrench::is_wrench(args.item_stack) && sneaking {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            valve_clicked(args.world, args.position, args.player, args.item_stack);
            return BlockActionResult::Success;
        }
        crank_turn(
            args.world,
            args.position,
            args.player,
            args.item_stack,
            sneaking,
        );
        BlockActionResult::Success
    }

    /// `ValveHandleBlock.clicked` with an empty hand.
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if !VALVE {
            if args.player.is_spectator() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            crank_turn(
                args.world,
                args.position,
                args.player,
                ItemStack::EMPTY,
                args.player.get_entity().is_sneaking(),
            );
            return BlockActionResult::Success;
        }
        if !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let held = args.player.inventory().held_item();
        valve_clicked(args.world, args.position, args.player, &held);
        BlockActionResult::Success
    }

    /// `ValveHandleScrollValueBehaviour.onShortInteract`: a tap on the
    /// value box turns the handle.
    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        if !VALVE {
            return BlockActionResult::Pass;
        }
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        valve_clicked(args.world, args.position, args.player, &held);
        BlockActionResult::Success
    }

    /// `ValveHandleScrollValueBehaviour.setValueSettings`: the angle.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if !VALVE || args.behaviour != 0 {
            return;
        }
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return;
        };
        let Some(crank) = crank_of(&entity) else {
            return;
        };
        let value = args.settings.value.max(1);
        if (args.settings.row, args.settings.value) != crank.settings() {
            feedback_sound(args.world, args.position);
        }
        let value = if args.settings.row == 0 {
            -value
        } else {
            value
        };
        if crank.angle.swap(value, Ordering::Relaxed) != value {
            args.world.update_block_entity(&entity);
        }
    }

    fn is_pathfindable(
        &self,
        _state: &BlockState,
        _kind: crate::block::PathComputationType,
    ) -> bool {
        false
    }
}

/// `HandCrankBlock.useItemOn`: the player turns the crank, and tires
/// unless an extendo grip lengthens their reach.
fn crank_turn(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    stack: &ItemStack,
    sneaking: bool,
) {
    let Some(entity) = world.get_block_entity(position) else {
        return;
    };
    let Some(crank) = crank_of(&entity) else {
        return;
    };
    crank.turn(world, sneaking);
    if !is_item(stack, "create:extendo_grip") {
        player.add_exhaustion(CRANK_SPEED as f32 * CRANK_HUNGER_MULTIPLIER);
    }
}

/// `HandCrankBlock.canSurvive`.
fn crank_survives(world: &World, position: &BlockPos, state: BlockStateId) -> bool {
    let Some(facing_dir) = facing(state) else {
        return false;
    };
    let behind = position.offset(facing_dir.opposite().to_offset());
    world
        .get_block_state(&behind)
        .get_block_collision_shapes()
        .next()
        .is_some()
}

/// `WaterWheelBlockEntity` and `LargeWaterWheelBlockEntity`: a generator
/// that reads the fluid flowing against its paddles.
pub struct WaterWheelBlockEntity {
    position: BlockPos,
    /// `getSize`: 1 for the water wheel, 2 for the large one.
    size: i32,
    kinetic: KineticCell,
    /// `flowScore`.
    flow_score: AtomicI32,
    /// `material`: the planks the wheel is shown as.
    material: Mutex<BlockStateId>,
    re_activate: AtomicBool,
    /// Ticks to the block's next `lazyTick`.
    lazy_countdown: AtomicU32,
}

impl WaterWheelBlockEntity {
    #[must_use]
    pub fn new(size: i32, position: BlockPos) -> Self {
        Self {
            position,
            size,
            kinetic: Mutex::new(KineticData::default()),
            flow_score: AtomicI32::new(0),
            material: Mutex::new(Self::default_material()),
            re_activate: AtomicBool::new(false),
            lazy_countdown: AtomicU32::new(0),
        }
    }

    fn default_material() -> BlockStateId {
        Block::SPRUCE_PLANKS.default_state.id
    }

    #[must_use]
    pub fn read(size: i32, nbt: &NbtCompound, position: BlockPos) -> Self {
        let wheel = Self::new(size, position);
        *wheel
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        wheel
            .flow_score
            .store(nbt.get_int("FlowScore").unwrap_or(0), Ordering::Relaxed);
        if let Some(material) = nbt.get_compound("Material").and_then(nbt_to_block_state)
            && Block::from_state_id(material) != &Block::AIR
        {
            *wheel
                .material
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = material;
        }
        wheel
    }

    /// `getAxis`.
    fn axis(&self, world: &Arc<World>) -> Axis {
        let (block, state) = world.get_block_and_state(&self.position);
        rotation::rotation(block, state.id).map_or(Axis::X, |it| it.axis)
    }

    /// `applyMaterialIfValid`: a plank block in hand becomes the wheel's
    /// material; whether it changed.
    fn apply_material(&self, world: &Arc<World>, stack: &ItemStack) -> bool {
        let Some(material) = Block::from_item_id(stack.item.id) else {
            return false;
        };
        let material = material.default_state.id;
        let mut current = self
            .material
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current == material
            || !Block::from_state_id(material).has_tag(&tag::Block::MINECRAFT_PLANKS)
        {
            return false;
        }
        *current = material;
        drop(current);
        self.tell(world);
        let position = self.position;
        let packet = pumpkin_protocol::java::client::play::CLevelEvent {
            event: 2001,
            location: position,
            data: i32::from(material.as_u16()),
            disable_relative_volume: false,
        };
        world.broadcast_to_chunk(position.chunk_position(), &packet);
        true
    }

    /// `determineAndApplyFlowScore`: what flows against the paddles, and
    /// which way.
    fn determine_flow_score(&self, world: &Arc<World>) {
        let axis = self.axis(world);
        let positive = Vector3::new(
            i32::from(axis == Axis::X),
            i32::from(axis == Axis::Y),
            i32::from(axis == Axis::Z),
        );
        let plane = Vector3::new(
            1.0 - f64::from(positive.x),
            1.0 - f64::from(positive.y),
            1.0 - f64::from(positive.z),
        );
        let mut score = 0;
        for offset in paddles(self.size, axis) {
            let target = self.position.offset(offset);
            let flow = fluid_flow(world, &target);
            let flow = Vector3::new(flow.x * plane.x, flow.y * plane.y, flow.z * plane.z);
            if flow.length_squared() == 0.0 {
                continue;
            }
            let flow = flow.normalize();
            let normal = offset.to_f64().normalize();
            let motion = rotate(normal, axis);
            let dot = flow.dot(&motion);
            if dot.abs() > 0.5 {
                score += i32::from(dot > 0.0) - i32::from(dot < 0.0);
            }
        }
        self.set_flow_score(world, score);
    }

    /// `setFlowScoreAndUpdate`.
    fn set_flow_score(&self, world: &Arc<World>, score: i32) {
        if self.flow_score.swap(score, Ordering::Relaxed) == score {
            return;
        }
        self.re_activate.store(true, Ordering::Relaxed);
        world
            .kinetics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attend(self.position);
        self.tell(world);
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    fn write_data(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(
            &self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            nbt,
        );
        nbt.put_int("FlowScore", self.flow_score.load(Ordering::Relaxed));
        let material = *self
            .material
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let NbtTag::Compound(material) = block_state_to_nbt(material) {
            nbt.put_compound("Material", material);
        }
    }
}

/// `WaterWheelBlockEntity.SMALL_OFFSETS` and `LARGE_OFFSETS`: where the
/// paddles of a wheel of `size` about `axis` meet the fluid.
fn paddles(size: i32, axis: Axis) -> Vec<Vector3<i32>> {
    let directions: Vec<BlockDirection> = BlockDirection::all()
        .into_iter()
        .filter(|direction| direction.to_axis() != axis)
        .collect();
    let mut offsets = Vec::new();
    for direction in &directions {
        if size == 1 {
            offsets.push(direction.to_offset());
            continue;
        }
        let own = direction.to_offset();
        let central = Vector3::new(own.x * 2, own.y * 2, own.z * 2);
        offsets.push(central);
        for second in &directions {
            if second.to_axis() == direction.to_axis() {
                continue;
            }
            offsets.push(central + second.to_offset());
        }
    }
    offsets
}

/// `LargeWaterWheelBlock.tick`: the eight structure blocks that hold a
/// large wheel about `axis`, each with the direction it points in: the
/// four beside it point at the wheel, the corners at the one beside.
fn holds(axis: Axis) -> Vec<(Vector3<i32>, BlockDirection)> {
    let mut holds = Vec::new();
    for side in BlockDirection::all()
        .into_iter()
        .filter(|side| side.to_axis() != axis)
    {
        holds.push((side.to_offset(), side));
        let corner = side.to_offset() + side.clockwise_around(axis).to_offset();
        holds.push((corner, side.clockwise_around(axis)));
    }
    holds
}

/// `VecHelper.rotate(vec, 90, axis)`: a quarter turn the way the wheel turns.
fn rotate(vec: Vector3<f64>, axis: Axis) -> Vector3<f64> {
    let (x, y, z) = (vec.x, vec.y, vec.z);
    match axis {
        Axis::X => Vector3::new(x, -z, y),
        Axis::Y => Vector3::new(z, y, -x),
        Axis::Z => Vector3::new(-y, x, z),
    }
}

/// `WaterWheelBlockEntity.getFlowVectorAtPosition`, on vanilla's
/// `FlowingFluid.getFlow`: the way and steepness the fluid at `position`
/// flows, a unit vector.
fn fluid_flow(world: &World, position: &BlockPos) -> Vector3<f64> {
    let (fluid, state) = world.get_fluid_and_fluid_state(position);
    if state.is_empty {
        // A bubble column flows the way its drag pulls.
        let block = world.get_block_and_state(position).0;
        if block.name == "minecraft:bubble_column" {
            return Vector3::new(
                0.0,
                if mods::state_prop(world.get_block_state_id(position), "drag_down") == Some("true")
                {
                    -1.0
                } else {
                    1.0
                },
                0.0,
            );
        }
        return Vector3::default();
    }
    let own = state.height;
    let mut x = 0.0;
    let mut z = 0.0;
    for direction in BlockDirection::all()
        .into_iter()
        .filter(BlockDirection::is_horizontal)
    {
        let side = position.offset(direction.to_offset());
        let (side_fluid, side_state) = world.get_fluid_and_fluid_state(&side);
        if !side_state.is_empty && !side_fluid.matches_type(fluid) {
            continue;
        }
        let mut height = if side_state.is_empty {
            0.0
        } else {
            side_state.height
        };
        let mut slope = 0.0;
        if height == 0.0 {
            if !blocks_motion(world, &side) {
                let (below_fluid, below) = world.get_fluid_and_fluid_state(&side.down());
                if below.is_empty || below_fluid.matches_type(fluid) {
                    height = if below.is_empty { 0.0 } else { below.height };
                    if height > 0.0 {
                        slope = own - (height - FLOW_DROP_HEIGHT);
                    }
                }
            }
        } else {
            slope = own - height;
        }
        if slope != 0.0 {
            x += f64::from(direction.to_offset().x) * f64::from(slope);
            z += f64::from(direction.to_offset().z) * f64::from(slope);
        }
    }
    let mut flow = Vector3::new(x, 0.0, z);
    if state.falling {
        for direction in BlockDirection::all()
            .into_iter()
            .filter(BlockDirection::is_horizontal)
        {
            let side = position.offset(direction.to_offset());
            if solid_face(world, &side, fluid, direction)
                || solid_face(world, &side.up(), fluid, direction)
            {
                flow = flow.normalize() + Vector3::new(0.0, -6.0, 0.0);
                break;
            }
        }
    }
    flow.normalize()
}

/// `BlockState.blocksMotion`.
fn blocks_motion(world: &World, position: &BlockPos) -> bool {
    world
        .get_block_state(position)
        .get_block_collision_shapes()
        .next()
        .is_some()
}

/// `FlowingFluid.isSolidFace`.
fn solid_face(
    world: &World,
    position: &BlockPos,
    fluid: &pumpkin_data::fluid::Fluid,
    side: BlockDirection,
) -> bool {
    let (there, state) = world.get_fluid_and_fluid_state(position);
    if !state.is_empty && there.matches_type(fluid) {
        return false;
    }
    !matches!(
        Block::from_state_id(world.get_block_state_id(position)).name,
        "minecraft:ice" | "minecraft:packed_ice" | "minecraft:blue_ice"
    ) && world.get_block_state(position).is_side_solid(side)
}

impl KineticEntity for WaterWheelBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn is_generator(&self) -> bool {
        true
    }

    /// `getGeneratedSpeed`: `clamp(flowScore, -1, 1) * 8 / size`.
    fn generated_speed(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        let score = self.flow_score.load(Ordering::Relaxed).clamp(-1, 1);
        score as f32 * WATER_WHEEL_SPEED / self.size as f32
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        if self.size == 1 {
            WATER_WHEEL_CAPACITY
        } else {
            LARGE_WATER_WHEEL_CAPACITY
        }
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }
}

impl BlockEntity for WaterWheelBlockEntity {
    /// `tick`: now and then the flow is read again, as water changes
    /// without telling its neighbours.
    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        let attend = count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            reactivated,
        );
        if self.lazy_countdown.fetch_add(1, Ordering::Relaxed) >= WATER_WHEEL_LAZY_RATE - 1 {
            self.lazy_countdown.store(0, Ordering::Relaxed);
            self.determine_flow_score(world);
        }
        if attend {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(1, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        if self.size == 1 {
            WATER_WHEEL
        } else {
            LARGE_WATER_WHEEL
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_data(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The water wheel behind `entity`.
fn wheel_of(entity: &Arc<dyn BlockEntity>) -> Option<&WaterWheelBlockEntity> {
    entity.as_any().downcast_ref()
}

/// The wheel's block: the water wheel and the large one share `useItemOn`.
fn wheel_use(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if let Some(entity) = args.world.get_block_entity(args.position)
        && let Some(wheel) = wheel_of(&entity)
        && wheel.apply_material(args.world, args.item_stack)
    {
        return BlockActionResult::Success;
    }
    BlockActionResult::PassToDefaultBlockAction
}

/// Schedules the wheel at `position` to read its flow, as `onPlace` and
/// `updateShape` do.
fn schedule_flow(world: &Arc<World>, block: &Block, position: &BlockPos) {
    if !world.is_block_tick_scheduled(position, block) {
        world.schedule_block_tick(block, *position, 1, TickPriority::Normal);
    }
}

/// Create's `WaterWheelBlock`: a wheel the flowing fluid around it turns.
pub struct WaterWheelBlock;

impl BlockMetadata for WaterWheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[WATER_WHEEL])
    }
}

impl BlockBehaviour for WaterWheelBlock {
    /// `getStateForPlacement`: as a `DirectionalKineticBlock`, facing the
    /// positive way of its axis.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let state = blocks::directional_kinetic_on(&args);
        let Some(axis) = facing(state).map(|facing| facing.to_axis()) else {
            return state;
        };
        with(
            args.block,
            state,
            "facing",
            direction_name(positive_of(axis)),
        )
        .unwrap_or(state)
    }

    /// `canSurvive`: water wheels beside it lie on its axis.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let Some(axis) = facing(args.state.id).map(|facing| facing.to_axis()) else {
            return true;
        };
        wheel_survives(world, *args.position, axis)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
        schedule_flow(args.world, args.block, args.position);
    }

    /// `updateShape` schedules the flow reading.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        schedule_flow(args.world, args.block, args.position);
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(wheel) = wheel_of(&entity)
        {
            wheel.determine_flow_score(args.world);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        wheel_use(&args)
    }

    fn is_pathfindable(
        &self,
        _state: &BlockState,
        _kind: crate::block::PathComputationType,
    ) -> bool {
        false
    }
}

/// `WaterWheelBlock.canSurvive`, for a wheel of `axis` at `position`.
fn wheel_survives(world: &World, position: BlockPos, axis: Axis) -> bool {
    for direction in BlockDirection::all() {
        let side = position.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&side);
        if block.name != WATER_WHEEL {
            continue;
        }
        let other_axis = facing(state.id).map(|facing| facing.to_axis());
        if other_axis != Some(axis) || direction.to_axis() != axis {
            return false;
        }
    }
    true
}

/// The positive direction of `axis`.
pub(super) const fn positive_of(axis: Axis) -> BlockDirection {
    match axis {
        Axis::X => BlockDirection::East,
        Axis::Y => BlockDirection::Up,
        Axis::Z => BlockDirection::South,
    }
}

/// Create's `LargeWaterWheelBlock`: a wheel of nine blocks' room, held by
/// structure blocks about it.
pub struct LargeWaterWheelBlock;

impl BlockMetadata for LargeWaterWheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[LARGE_WATER_WHEEL])
    }
}

impl BlockBehaviour for LargeWaterWheelBlock {
    /// `getStateForPlacement`: as a shaft's; an `extension` where the
    /// block behind it along the axis is a large wheel too.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let state = blocks::shaft_on(&args);
        let Some(axis) = mods::state_prop(state, "axis").and_then(axis_of) else {
            return state;
        };
        let behind = args.position.offset(negative_of(axis).to_offset());
        let extension =
            Block::from_state_id(args.world.get_block_state_id(&behind)).name == LARGE_WATER_WHEEL;
        with(
            args.block,
            state,
            "extension",
            if extension { "true" } else { "false" },
        )
        .unwrap_or(state)
    }

    /// `getStateForPlacement`: the eight blocks about the wheel in its
    /// plane can be replaced.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let Some(axis) = mods::state_prop(args.state.id, "axis").and_then(axis_of) else {
            return true;
        };
        holds(axis).iter().all(|(offset, _)| {
            let (_, state) = world.get_block_and_state(&args.position.offset(*offset));
            state.is_air() || state.replaceable()
        })
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
        schedule_flow(args.world, args.block, args.position);
    }

    /// `updateShape`: an `extension` while the block behind it along the
    /// axis is a large wheel.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let Some(axis) = mods::state_prop(args.state_id, "axis").and_then(axis_of) else {
            return args.state_id;
        };
        if args.direction != negative_of(axis) {
            return args.state_id;
        }
        let extension = Block::from_state_id(args.neighbor_state_id).name == LARGE_WATER_WHEEL;
        with(
            args.block,
            args.state_id,
            "extension",
            if extension { "true" } else { "false" },
        )
        .unwrap_or(args.state_id)
    }

    /// `tick`: the structure blocks go where the wheel needs them, then
    /// the flow is read.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let Some(axis) = mods::state_prop(state, "axis").and_then(axis_of) else {
            return;
        };
        let Some(structure) = Block::from_registry_key(STRUCTURE) else {
            return;
        };
        for (offset, holds_towards) in holds(axis) {
            let target = args.position.offset(offset);
            let target_state = args.world.get_block_state_id(&target);
            let Some(required) = with(
                structure,
                structure.default_state.id,
                "facing",
                direction_name(holds_towards.opposite()),
            ) else {
                continue;
            };
            if target_state == required {
                continue;
            }
            let (_, state) = args.world.get_block_and_state(&target);
            if !(state.is_air() || state.replaceable()) {
                args.world
                    .break_block(args.position, None, BlockFlags::SKIP_DROPS);
                return;
            }
            args.world
                .set_block_state(&target, required, BlockFlags::NOTIFY_ALL);
        }
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(wheel) = wheel_of(&entity)
        {
            wheel.determine_flow_score(args.world);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        wheel_use(&args)
    }

    fn is_pathfindable(
        &self,
        _state: &BlockState,
        _kind: crate::block::PathComputationType,
    ) -> bool {
        false
    }
}

/// `WaterWheelStructuralBlock`: the blocks that hold a large wheel.
pub const STRUCTURE: &str = "create:water_wheel_structure";

/// The negative direction of `axis`.
pub(super) const fn negative_of(axis: Axis) -> BlockDirection {
    positive_of(axis).opposite()
}

fn axis_of(name: &str) -> Option<Axis> {
    match name {
        "x" => Some(Axis::X),
        "y" => Some(Axis::Y),
        "z" => Some(Axis::Z),
        _ => None,
    }
}

/// `WaterWheelStructuralBlock.stillValid`: the structure block still
/// points at a large wheel, through another structure block or directly.
fn structure_valid(
    world: &World,
    position: &BlockPos,
    state: BlockStateId,
    directly_adjacent: bool,
) -> bool {
    if Block::from_state_id(state).name != STRUCTURE {
        return false;
    }
    let Some(direction) = facing(state) else {
        return false;
    };
    let targeted = position.offset(direction.to_offset());
    let (_, targeted_state) = world.get_block_and_state(&targeted);
    if !directly_adjacent && structure_valid(world, &targeted, targeted_state.id, true) {
        return true;
    }
    Block::from_state_id(targeted_state.id).name == LARGE_WATER_WHEEL
        && mods::state_prop(targeted_state.id, "axis")
            != Some(match direction.to_axis() {
                Axis::X => "x",
                Axis::Y => "y",
                Axis::Z => "z",
            })
}

/// `WaterWheelStructuralBlock.getMaster`.
fn structure_master(world: &World, position: &BlockPos, state: BlockStateId) -> BlockPos {
    let mut position = *position;
    let mut state = state;
    loop {
        let Some(direction) = facing(state) else {
            return position;
        };
        let targeted = position.offset(direction.to_offset());
        let targeted_state = world.get_block_state_id(&targeted);
        if Block::from_state_id(targeted_state).name != STRUCTURE {
            return targeted;
        }
        position = targeted;
        state = targeted_state;
    }
}

/// Create's `WaterWheelStructuralBlock`: holds a large wheel together,
/// and goes with it.
pub struct WaterWheelStructuralBlock;

impl BlockMetadata for WaterWheelStructuralBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STRUCTURE])
    }
}

impl BlockBehaviour for WaterWheelStructuralBlock {
    /// `updateShape`: the wheel is told its hold changed, or a structure
    /// block with nothing to hold checks itself.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if structure_valid(args.world, args.position, state, false) {
            let master = structure_master(args.world, args.position, state);
            let block = Block::from_state_id(args.world.get_block_state_id(&master));
            schedule_flow(args.world, block, &master);
        } else if !args
            .world
            .is_block_tick_scheduled(args.position, args.block)
        {
            args.world
                .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
        }
    }

    /// `tick`: with nothing to hold, the structure block goes.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if !structure_valid(args.world, args.position, state, false) {
            args.world.set_block_state(
                args.position,
                Block::AIR.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }
    }

    /// `onRemove`: taking a structure block away takes the wheel with it.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if !structure_valid(args.world, args.position, args.old_state_id, false) {
            return;
        }
        let master = structure_master(args.world, args.position, args.old_state_id);
        args.world
            .break_block(&master, None, BlockFlags::NOTIFY_ALL);
    }

    /// `playerWillDestroy`: in creative the wheel goes without drops.
    fn broken(&self, args: BrokenArgs<'_>) {
        if args.player.gamemode.load() != GameMode::Creative
            || !structure_valid(args.world, args.position, args.state.id, false)
        {
            return;
        }
        let master = structure_master(args.world, args.position, args.state.id);
        args.world
            .break_block(&master, None, BlockFlags::SKIP_DROPS);
    }

    /// `useItemOn`: the wheel takes the material.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if !structure_valid(args.world, args.position, state, false) {
            return BlockActionResult::Fail;
        }
        if wrench::is_wrench(args.item_stack) && args.player.get_entity().is_sneaking() {
            let master = structure_master(args.world, args.position, state);
            let block = Block::from_state_id(args.world.get_block_state_id(&master));
            return wrench::sneaked(args.world, args.player, block, &master, args.item_stack);
        }
        let master = structure_master(args.world, args.position, state);
        let wheel = args.world.get_block_entity(&master);
        if wheel
            .as_ref()
            .and_then(wheel_of)
            .is_some_and(|wheel| wheel.apply_material(args.world, args.item_stack))
        {
            return BlockActionResult::Success;
        }
        drop(wheel);
        BlockActionResult::Fail
    }
}

/// The block entity of one of Create's generators of the type `kind`, as a
/// new one at `position`; `None` for any other type.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    Some(match kind {
        HAND_CRANK => Arc::new(CrankBlockEntity::new(false, position)),
        VALVE_HANDLE => Arc::new(CrankBlockEntity::new(true, position)),
        WATER_WHEEL => Arc::new(WaterWheelBlockEntity::new(1, position)),
        LARGE_WATER_WHEEL => Arc::new(WaterWheelBlockEntity::new(2, position)),
        _ => return None,
    })
}

/// The same from the NBT a chunk or a move kept of it.
#[must_use]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    Some(match kind {
        HAND_CRANK => Arc::new(CrankBlockEntity::read(false, nbt, position)),
        VALVE_HANDLE => Arc::new(CrankBlockEntity::read(true, nbt, position)),
        WATER_WHEEL => Arc::new(WaterWheelBlockEntity::read(1, nbt, position)),
        LARGE_WATER_WHEEL => Arc::new(WaterWheelBlockEntity::read(2, nbt, position)),
        _ => return None,
    })
}

/// `ValveHandleBlockEntity.activate`'s numbers for an angle: the ticks the
/// turn takes at 32 RPM, the angle it starts and ends on, and the degrees
/// it turns.
fn valve_turn(value: i32) -> (i32, i32, i32, i32) {
    let target = value.abs();
    let degrees_per_tick = kinetics::convert_to_angular(CRANK_SPEED as f32);
    // Always overshoot, the target stops early.
    let in_use = (f64::from(target) / f64::from(degrees_per_tick)).ceil() as i32 + 2;
    // `startAngle` from the server's `independentAngle`, which is 0.
    let start_angle = 0;
    let turn = if target > 135 { 180 } else { 90 } * value.signum();
    let target_angle = ((start_angle + turn) as f32 / 90.0).round() as i32 * 90;
    (in_use, start_angle, target_angle, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wheel_reads_its_paddles_in_its_own_plane() {
        // A water wheel meets the fluid on its four sides across its axis.
        assert_eq!(paddles(1, Axis::Y).len(), 4);
        assert!(paddles(1, Axis::Y).iter().all(|offset| offset.y == 0));
        // A large one on the three blocks out along each of them.
        let large = paddles(2, Axis::X);
        assert_eq!(large.len(), 12);
        assert!(
            large
                .iter()
                .all(|offset| offset.x == 0 && offset.y.abs() + offset.z.abs() >= 2)
        );
        // The eight structure blocks are the ring right about the wheel.
        let holds = holds(Axis::Z);
        assert_eq!(holds.len(), 8);
        assert!(
            holds
                .iter()
                .all(|(offset, _)| offset.z == 0 && offset.length_squared() <= 2)
        );
        // `VecHelper.rotate` a quarter turn about each axis.
        assert_eq!(
            rotate(Vector3::new(0.0, 1.0, 0.0), Axis::X),
            Vector3::new(0.0, 0.0, 1.0)
        );
        assert_eq!(
            rotate(Vector3::new(1.0, 0.0, 0.0), Axis::Y),
            Vector3::new(0.0, 0.0, -1.0)
        );
        assert_eq!(
            rotate(Vector3::new(0.0, 1.0, 0.0), Axis::Z),
            Vector3::new(-1.0, 0.0, 0.0)
        );
    }

    #[test]
    fn a_handle_turns_by_its_angle_over_the_ticks_it_takes_at_32_rpm() {
        // 45 degrees at 9.6 degrees a tick: 5 ticks by `ceil`, and two more
        // for the overshoot.
        let (in_use, _, turn, degrees) = valve_turn(45);
        assert_eq!((in_use, turn, degrees), (7, 90, 45));
        // Past 135 degrees a turn rounds to half a turn.
        assert_eq!(valve_turn(180), (21, 0, 180, 180));
        // The other way round.
        assert_eq!(valve_turn(-45), (7, 0, -90, 45));
    }
}
