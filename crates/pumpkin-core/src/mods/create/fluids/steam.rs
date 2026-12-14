//! Create's steam engine, powered shaft, flywheel, steam whistle and whistle
//! extensions.
//!
//! Ported from `com.simibubi.create.content.kinetics.steamEngine`, `flywheel`,
//! and `content.decoration.steamWhistle` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::tank;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs,
    UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, flag, set_props};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::logistics::inventory;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::world::World;

/// Block / BE registry IDs.
pub const STEAM_ENGINE: &str = "create:steam_engine";
pub const POWERED_SHAFT: &str = "create:powered_shaft";
pub const FLYWHEEL: &str = "create:flywheel";
pub const STEAM_WHISTLE: &str = "create:steam_whistle";
pub const STEAM_WHISTLE_EXTENSION: &str = "create:steam_whistle_extension";

/// `CStress.setCapacity(1024.0)` on `create:steam_engine`.
const STEAM_ENGINE_CAPACITY: f32 = 1024.0;
/// Maximum whistle extension blocks above a steam whistle (6 blocks = 12 half-steps).
const MAX_WHISTLE_EXTENSIONS: i32 = 6;

// ---------------------------------------------------------------------------
// Steam Engine
// ---------------------------------------------------------------------------

/// Direction pointing FROM the steam engine INTO its attached fluid tank.
#[must_use]
pub fn engine_attached_dir(state: BlockStateId) -> BlockDirection {
    let facing = crate::mods::create::decoration::facing_of(state).unwrap_or(BlockDirection::North);
    match mods::state_prop(state, "face") {
        Some("floor") => BlockDirection::Down,
        Some("ceiling") => BlockDirection::Up,
        _ => facing.opposite(),
    }
}

/// Direction pointing AWAY from the fluid tank toward the powered shaft.
#[must_use]
pub fn engine_outward_dir(state: BlockStateId) -> BlockDirection {
    engine_attached_dir(state).opposite()
}

/// Create's `SteamEngineBlockEntity`.
pub struct SteamEngineBlockEntity {
    position: BlockPos,
    /// `0 = CLOCKWISE`, `1 = COUNTER_CLOCKWISE`.
    rotation_dir: AtomicI32,
}

impl SteamEngineBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            rotation_dir: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        be.rotation_dir.store(
            nbt.get_int("ScrollValue").unwrap_or(0).clamp(0, 1),
            Ordering::Relaxed,
        );
        be
    }

    fn shaft_pos(&self, world: &World) -> BlockPos {
        let outward = engine_outward_dir(world.get_block_state_id(&self.position));
        self.position.offset(outward.to_offset() * 2)
    }

    fn tank_pos(&self, world: &World) -> BlockPos {
        let inward = engine_attached_dir(world.get_block_state_id(&self.position));
        self.position.offset(inward.to_offset())
    }

    /// Converts an aligned `create:shaft` 2 blocks ahead into `create:powered_shaft`.
    fn attach_shaft(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let outward = engine_outward_dir(state);
        let shaft_pos = self.shaft_pos(world);
        let (block, s_state) = world.get_block_and_state(&shaft_pos);
        if block.name != "create:shaft" {
            return;
        }
        let Some(axis_str) = mods::state_prop(s_state.id, "axis") else {
            return;
        };
        if axis_str == crate::mods::create::contraption::axis_name(outward.to_axis()) {
            return;
        }
        if let Some(powered) = Block::from_registry_key(POWERED_SHAFT) {
            let next = set_props(
                powered,
                powered.default_state.id,
                &[
                    ("axis", axis_str),
                    ("waterlogged", bool_str(flag(s_state.id, "waterlogged"))),
                ],
            );
            if let Some(old_be) = world.get_block_entity(&shaft_pos) {
                kinetics::removed(world, &old_be);
            }
            world.set_block_state(&shaft_pos, next, BlockFlags::NOTIFY_ALL);
            world.add_block_entity(Arc::new(PoweredShaftBlockEntity::new(shaft_pos)));
            kinetics::reset(world, &shaft_pos);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for SteamEngineBlockEntity {
    fn resource_location(&self) -> &'static str {
        STEAM_ENGINE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let tank_pos = self.tank_pos(world);
        // `SteamEngineBlockEntity.isValid` checks `create:fluid_tank` specifically.
        if world.get_block(&tank_pos).name != tank::FLUID_TANK {
            return;
        }
        let Some(tank_be) = tank::tank_at(world, &tank_pos) else {
            return;
        };
        let (_, _, eff) = tank_be.boiler_status(world);
        let shaft_pos = self.shaft_pos(world);
        if world.get_block(&shaft_pos).name == "create:shaft" {
            self.attach_shaft(world);
        }
        let Some(shaft_be) = powered_shaft_at(world, &shaft_pos) else {
            return;
        };
        let shaft_state = world.get_block_state_id(&shaft_pos);
        let target_axis = mods::state_prop(shaft_state, "axis");
        let mut dir = if self.rotation_dir.load(Ordering::Relaxed) == 0 {
            1
        } else {
            -1
        };
        if target_axis == Some("z") {
            dir = -dir;
        }
        shaft_be.update_from_engine(world, self.position, dir, eff.clamp(0.0, 1.0));
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("ScrollValue", self.rotation_dir.load(Ordering::Relaxed));
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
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

/// Create's `SteamEngineBlock` (`create:steam_engine`).
pub struct SteamEngineBlock;

impl BlockMetadata for SteamEngineBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STEAM_ENGINE])
    }
}

impl BlockBehaviour for SteamEngineBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let behind = args
            .position
            .offset(engine_attached_dir(args.state.id).to_offset());
        world.get_block(&behind).name == tank::FLUID_TANK
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked = args.direction.opposite();
        let horiz = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        let (face, facing) = match clicked {
            BlockDirection::Up => ("floor", horiz),
            BlockDirection::Down => ("ceiling", horiz),
            h => ("wall", h),
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("face", face),
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SteamEngineBlockEntity::new(*args.position)));
        }
        let state = args.world.get_block_state_id(args.position);
        let tank_pos = args.position.offset(engine_attached_dir(state).to_offset());
        if let Some(t) = tank::tank_at(args.world, &tank_pos) {
            t.notify_boiler_changed(args.world);
        }
        if let Some(be) = args.world.get_block_entity(args.position)
            && let Some(eng) = be.as_any().downcast_ref::<SteamEngineBlockEntity>()
        {
            eng.attach_shaft(args.world);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            let tank_pos = args
                .position
                .offset(engine_attached_dir(args.old_state_id).to_offset());
            if let Some(t) = tank::tank_at(args.world, &tank_pos) {
                t.notify_boiler_changed(args.world);
            }
            let shaft_pos = args
                .position
                .offset(engine_outward_dir(args.old_state_id).to_offset() * 2);
            if let Some(shaft) = powered_shaft_at(args.world, &shaft_pos) {
                shaft.detach_engine(args.world, *args.position);
            }
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if let Some(be) = args.world.get_block_entity(args.position)
            && let Some(eng) = be.as_any().downcast_ref::<SteamEngineBlockEntity>()
        {
            eng.rotation_dir
                .store(args.settings.value.clamp(0, 1), Ordering::Relaxed);
            eng.sync(args.world);
            feedback_sound(args.world, args.position);
        }
    }
}

// ---------------------------------------------------------------------------
// Powered Shaft (GeneratingKineticBlockEntity)
// ---------------------------------------------------------------------------

struct PoweredShaftState {
    movement_direction: i32,
    initial_ticks: i32,
    engine_pos: Option<BlockPos>,
    engine_efficiency: f32,
}

/// Create's `PoweredShaftBlockEntity`: generates 16/32/48/64 RPM and up to
/// 16,384 SU from an attached `SteamEngineBlockEntity`.
pub struct PoweredShaftBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    re_activate: AtomicBool,
    state: Mutex<PoweredShaftState>,
}

impl PoweredShaftBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            re_activate: AtomicBool::new(false),
            state: Mutex::new(PoweredShaftState {
                movement_direction: 0,
                initial_ticks: 3,
                engine_pos: None,
                engine_efficiency: 0.0,
            }),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.movement_direction = nbt.get_int("Direction").unwrap_or(0);
        s.initial_ticks = nbt.get_int("Warmup").unwrap_or(0);
        if let Some(rel) = inventory::read_block_pos(nbt, "EnginePos") {
            s.engine_pos = Some(BlockPos(position.0 - rel.0));
        }
        s.engine_efficiency = nbt.get_float("EnginePower").unwrap_or(0.0);
        drop(s);
        be
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `PoweredShaftBlockEntity.getGeneratedSpeed` and `calculateAddedStressCapacity`.
    #[must_use]
    pub fn compute_output(direction: i32, efficiency: f32) -> (f32, f32) {
        if efficiency <= 0.0 || direction == 0 {
            return (0.0, 0.0);
        }
        let combined = efficiency * STEAM_ENGINE_CAPACITY;
        let modifier = if efficiency >= 1.0 {
            4
        } else {
            1 + ((efficiency * 4.0).floor() as i32).min(2)
        };
        let speed = (direction * 16 * modifier) as f32;
        let capacity = combined / modifier as f32;
        (speed, capacity)
    }

    fn update_from_engine(
        &self,
        world: &Arc<World>,
        engine_pos: BlockPos,
        direction: i32,
        efficiency: f32,
    ) {
        let changed = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.initial_ticks > 0 {
                return;
            }
            if s.engine_pos.is_some_and(|p| p != engine_pos) {
                return;
            }
            let prev = (s.engine_pos, s.movement_direction, s.engine_efficiency);
            s.engine_pos = Some(engine_pos);
            s.movement_direction = direction;
            s.engine_efficiency = efficiency;
            prev.0 != s.engine_pos
                || prev.1 != s.movement_direction
                || (prev.2 - s.engine_efficiency).abs() > 1e-4
        };
        if changed {
            self.re_activate.store(true, Ordering::Relaxed);
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
            if let Some(be) = world.get_block_entity(&self.position) {
                world.update_block_entity(&be);
            }
        }
    }

    fn detach_engine(&self, world: &Arc<World>, engine_pos: BlockPos) {
        let revert = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.engine_pos == Some(engine_pos) || s.engine_pos.is_none() {
                s.engine_pos = None;
                s.engine_efficiency = 0.0;
                s.movement_direction = 0;
                true
            } else {
                false
            }
        };
        if revert && let Some(shaft_block) = Block::from_registry_key("create:shaft") {
            let state = world.get_block_state_id(&self.position);
            let axis = mods::state_prop(state, "axis").unwrap_or("y");
            let water = bool_str(flag(state, "waterlogged"));
            let next = set_props(
                shaft_block,
                shaft_block.default_state.id,
                &[("axis", axis), ("waterlogged", water)],
            );
            if let Some(old_be) = world.get_block_entity(&self.position) {
                kinetics::removed(world, &old_be);
            }
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            if let Some(new_be) =
                crate::mods::create_block_entity("create:simple_kinetic", self.position)
            {
                world.add_block_entity(new_be);
            }
            kinetics::reset(world, &self.position);
        }
    }
}

impl KineticEntity for PoweredShaftBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn is_generator(&self) -> bool {
        true
    }

    fn generated_speed(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::compute_output(s.movement_direction, s.engine_efficiency).0
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::compute_output(s.movement_direction, s.engine_efficiency).1
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }
}

impl BlockEntity for PoweredShaftBlockEntity {
    fn resource_location(&self) -> &'static str {
        POWERED_SHAFT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), reactivated) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.initial_ticks > 0 {
            s.initial_ticks -= 1;
        }
        let engine_gone = s
            .engine_pos
            .is_some_and(|p| world.get_block(&p).name != STEAM_ENGINE);
        let old_eng = s.engine_pos;
        drop(s);
        if engine_gone && let Some(eng) = old_eng {
            self.detach_engine(world, eng);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("Direction", s.movement_direction);
        if s.initial_ticks > 0 {
            nbt.put_int("Warmup", s.initial_ticks);
        }
        if let Some(eng) = s.engine_pos {
            inventory::write_block_pos(nbt, "EnginePos", BlockPos(self.position.0 - eng.0));
            nbt.put_float("EnginePower", s.engine_efficiency);
            nbt.put_string("EngineType", STEAM_ENGINE.to_owned());
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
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

fn powered_shaft_at(world: &World, pos: &BlockPos) -> Option<Arc<PoweredShaftBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `PoweredShaftBlock` (`create:powered_shaft`).
pub struct PoweredShaftBlock;

impl BlockMetadata for PoweredShaftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[POWERED_SHAFT])
    }
}

impl BlockBehaviour for PoweredShaftBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PoweredShaftBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = args.world.get_block_entity(args.position)
        {
            kinetics::removed(args.world, &be);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// Flywheel
// ---------------------------------------------------------------------------

/// Create's `FlywheelBlockEntity`: decorative 0-SU kinetic passthrough.
pub struct FlywheelBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
}

impl FlywheelBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        be
    }
}

impl KineticEntity for FlywheelBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
}

impl BlockEntity for FlywheelBlockEntity {
    fn resource_location(&self) -> &'static str {
        FLYWHEEL
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            false,
        ) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&data, nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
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

/// Create's `FlywheelBlock` (`create:flywheel`).
pub struct FlywheelBlock;

impl BlockMetadata for FlywheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[FLYWHEEL])
    }
}

impl BlockBehaviour for FlywheelBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let axis = kinetics::blocks::preferred_axis(args.world, args.position)
            .unwrap_or_else(|| args.direction.opposite().to_axis());
        set_props(
            args.block,
            args.block.default_state.id,
            &[("axis", crate::mods::create::contraption::axis_name(axis))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FlywheelBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = args.world.get_block_entity(args.position)
        {
            kinetics::removed(args.world, &be);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// Steam Whistle & Extension
// ---------------------------------------------------------------------------

/// Direction pointing FROM a steam whistle INTO its attached fluid tank.
#[must_use]
pub fn whistle_attached_dir(state: BlockStateId) -> BlockDirection {
    if flag(state, "wall") {
        crate::mods::create::decoration::facing_of(state).unwrap_or(BlockDirection::North)
    } else {
        BlockDirection::Down
    }
}

/// Create's `WhistleBlockEntity` (`create:steam_whistle`).
pub struct WhistleBlockEntity {
    position: BlockPos,
    pitch: AtomicI32,
    sound_cooldown: AtomicI32,
}

impl WhistleBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            pitch: AtomicI32::new(0),
            sound_cooldown: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        be.pitch.store(
            nbt.get_int("Pitch").unwrap_or(0).clamp(0, 24),
            Ordering::Relaxed,
        );
        be
    }

    /// Recomputes `Pitch` (0..=24 half-steps) from extension blocks stacked above.
    pub fn update_pitch(&self, world: &Arc<World>) {
        let mut pitch = 0i32;
        for dy in 1..=MAX_WHISTLE_EXTENSIONS {
            let pos = self.position.up_height(dy);
            let (block, state) = world.get_block_and_state(&pos);
            if block.name != STEAM_WHISTLE_EXTENSION {
                break;
            }
            pitch += match mods::state_prop(state.id, "shape") {
                Some("double" | "double_connected") => 2,
                _ => 1,
            };
        }
        let pitch = pitch.clamp(0, 24);
        if self.pitch.swap(pitch, Ordering::Relaxed) != pitch
            && let Some(be) = world.get_block_entity(&self.position)
        {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for WhistleBlockEntity {
    fn resource_location(&self) -> &'static str {
        STEAM_WHISTLE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        if !flag(state, "powered") {
            self.sound_cooldown.store(0, Ordering::Relaxed);
            return;
        }
        let cd = self.sound_cooldown.load(Ordering::Relaxed);
        if cd > 0 {
            self.sound_cooldown.store(cd - 1, Ordering::Relaxed);
            return;
        }
        let tank_pos = self
            .position
            .offset(whistle_attached_dir(state).to_offset());
        let heated = tank::tank_at(world, &tank_pos).is_some_and(|t| t.boiler_status(world).1);
        if heated {
            let pitch = self.pitch.load(Ordering::Relaxed);
            let freq = 2.0f32.powf(-(pitch as f32) / 12.0);
            world.play_sound_fine(
                Sound::BlockNoteBlockFlute,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.5,
                freq.clamp(0.5, 2.0),
            );
            self.sound_cooldown.store(10, Ordering::Relaxed);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("Pitch", self.pitch.load(Ordering::Relaxed));
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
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

fn whistle_at(world: &World, pos: &BlockPos) -> Option<Arc<WhistleBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

fn update_whistle_root(world: &Arc<World>, mut pos: BlockPos) {
    for _ in 0..=(MAX_WHISTLE_EXTENSIONS + 1) {
        if let Some(w) = whistle_at(world, &pos) {
            w.update_pitch(world);
            return;
        }
        pos = pos.down();
    }
}

/// Extends a whistle column upward by 1 half-step (`single` -> `double` -> new `single`).
fn increment_whistle(world: &Arc<World>, base_pos: BlockPos) -> bool {
    let base_state = world.get_block_state_id(&base_pos);
    let size = mods::state_prop(base_state, "size").unwrap_or("medium");
    let Some(ext_block) = Block::from_registry_key(STEAM_WHISTLE_EXTENSION) else {
        return false;
    };
    for dy in 1..=MAX_WHISTLE_EXTENSIONS {
        let pos = base_pos.up_height(dy);
        let (block, state) = world.get_block_and_state(&pos);
        if block.name == STEAM_WHISTLE_EXTENSION {
            if mods::state_prop(state.id, "shape") == Some("single") {
                let next = set_props(block, state.id, &[("shape", "double"), ("size", size)]);
                world.set_block_state(&pos, next, BlockFlags::NOTIFY_ALL);
                update_whistle_root(world, base_pos);
                return true;
            }
            continue;
        }
        if state.replaceable() {
            // Mark extension directly below as `double_connected`.
            if dy > 1 {
                let below = pos.down();
                let (bb, bs) = world.get_block_and_state(&below);
                if bb.name == STEAM_WHISTLE_EXTENSION {
                    let conn = set_props(bb, bs.id, &[("shape", "double_connected")]);
                    world.set_block_state(&below, conn, BlockFlags::NOTIFY_ALL);
                }
            }
            let next = set_props(
                ext_block,
                ext_block.default_state.id,
                &[("shape", "single"), ("size", size)],
            );
            world.set_block_state(&pos, next, BlockFlags::NOTIFY_ALL);
            update_whistle_root(world, base_pos);
            return true;
        }
        return false;
    }
    false
}

/// Create's `WhistleBlock` (`create:steam_whistle`).
pub struct SteamWhistleBlock;

impl BlockMetadata for SteamWhistleBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STEAM_WHISTLE])
    }
}

impl BlockBehaviour for SteamWhistleBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let target = args
            .position
            .offset(whistle_attached_dir(args.state.id).to_offset());
        matches!(
            world.get_block(&target).name,
            tank::FLUID_TANK | tank::CREATIVE_FLUID_TANK
        )
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked = args.direction.opposite();
        let (wall, facing) = if clicked.is_horizontal() {
            (true, clicked.opposite())
        } else {
            (
                false,
                args.player
                    .get_entity()
                    .get_horizontal_facing()
                    .opposite()
                    .to_block_direction(),
            )
        };
        let powered = block_receives_redstone_power(args.world, args.position);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("wall", bool_str(wall)),
                ("powered", bool_str(powered)),
                ("size", "medium"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(WhistleBlockEntity::new(*args.position)));
        }
        let state = args.world.get_block_state_id(args.position);
        let tank_pos = args
            .position
            .offset(whistle_attached_dir(state).to_offset());
        if let Some(t) = tank::tank_at(args.world, &tank_pos) {
            t.notify_boiler_changed(args.world);
        }
        update_whistle_root(args.world, *args.position);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = block_receives_redstone_power(args.world, args.position);
        if flag(state, "powered") != powered {
            let next = set_props(args.block, state, &[("powered", bool_str(powered))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
        update_whistle_root(args.world, *args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            let tank_pos = args
                .position
                .offset(whistle_attached_dir(args.old_state_id).to_offset());
            if let Some(t) = tank::tank_at(args.world, &tank_pos) {
                t.notify_boiler_changed(args.world);
            }
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let state = args.world.get_block_state_id(args.position);
            let next_size = match mods::state_prop(state, "size") {
                Some("small") => "medium",
                Some("medium") => "large",
                _ => "small",
            };
            let next = set_props(args.block, state, &[("size", next_size)]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            // Propagate size to extensions above.
            for dy in 1..=MAX_WHISTLE_EXTENSIONS {
                let p = args.position.up_height(dy);
                let (b, s) = args.world.get_block_and_state(&p);
                if b.name != STEAM_WHISTLE_EXTENSION {
                    break;
                }
                let ns = set_props(b, s.id, &[("size", next_size)]);
                args.world.set_block_state(&p, ns, BlockFlags::NOTIFY_ALL);
            }
            return BlockActionResult::Success;
        }
        if is_item(args.item_stack, STEAM_WHISTLE) && increment_whistle(args.world, *args.position)
        {
            if args.player.gamemode.load() != GameMode::Creative {
                args.item_stack.decrement(1);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `WhistleExtenderBlock` (`create:steam_whistle_extension`).
pub struct SteamWhistleExtensionBlock;

impl BlockMetadata for SteamWhistleExtensionBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STEAM_WHISTLE_EXTENSION])
    }
}

impl BlockBehaviour for SteamWhistleExtensionBlock {
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let (below_block, below_state) = args.world.get_block_and_state(&args.position.down());
        if !matches!(below_block.name, STEAM_WHISTLE | STEAM_WHISTLE_EXTENSION) {
            return Block::AIR.default_state.id;
        }
        let size = mods::state_prop(below_state.id, "size").unwrap_or("medium");
        let above_ext = args.world.get_block(&args.position.up()).name == STEAM_WHISTLE_EXTENSION;
        let shape = match mods::state_prop(args.state_id, "shape") {
            Some("single") => "single",
            _ if above_ext => "double_connected",
            _ => "double",
        };
        set_props(
            args.block,
            args.state_id,
            &[("size", size), ("shape", shape)],
        )
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        update_whistle_root(args.world, args.position.down());
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if is_item(args.item_stack, STEAM_WHISTLE) {
            let mut root = *args.position;
            for _ in 0..=MAX_WHISTLE_EXTENSIONS {
                root = root.down();
                if args.world.get_block(&root).name == STEAM_WHISTLE {
                    if increment_whistle(args.world, root) {
                        if args.player.gamemode.load() != GameMode::Creative {
                            args.item_stack.decrement(1);
                        }
                        return BlockActionResult::Success;
                    }
                    break;
                }
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powered_shaft_speed_and_capacity_match_create_steam_boiler_tiers() {
        // Passive boiler (eff = 0.125): 16 RPM, 128 SU/RPM -> 2048 SU total
        let (s, c) = PoweredShaftBlockEntity::compute_output(1, 0.125);
        assert_eq!(s, 16.0);
        assert!((s * c - 2048.0).abs() < 0.01);
        // Full active boiler (eff = 1.0): 64 RPM, 256 SU/RPM -> 16384 SU total
        let (s, c) = PoweredShaftBlockEntity::compute_output(1, 1.0);
        assert_eq!(s, 64.0);
        assert!((s * c - 16384.0).abs() < 0.01);
        // Half efficiency (eff = 0.5): 48 RPM, 170.67 SU/RPM -> 8192 SU total
        let (s, c) = PoweredShaftBlockEntity::compute_output(1, 0.5);
        assert_eq!(s, 48.0);
        assert!((s * c - 8192.0).abs() < 0.01);
    }
}
