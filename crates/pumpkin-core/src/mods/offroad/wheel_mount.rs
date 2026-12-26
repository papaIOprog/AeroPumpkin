//! Offroad's wheel mount (`offroad:wheel_mount`): a `HorizontalKineticBlock`
//! holding one tire item (`#offroad:tire` catalog), with a scroll value box
//! for suspension strength (default 10) and kinetic drive from the back face.
//!
//! The sub-level suspension, steering, braking, and traction impulses run in
//! `world/sublevel/wheel.rs`. `O:` is `dev.ryanhcode.offroad.content.blocks.wheel_mount`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, OnStateReplacedArgs, PlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::logistics::inventory::downcast_block_entity;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

/// Block & block entity ID in the pack dump.
pub const WHEEL_MOUNT: &str = "offroad:wheel_mount";

/// Default suspension strength (`ScrollValueBehaviour` default in Offroad).
pub const DEFAULT_SUSPENSION_STRENGTH: i32 = 10;
/// Minimum suspension strength on the value box.
pub const MIN_SUSPENSION_STRENGTH: i32 = 1;
/// Maximum suspension strength on the value box.
pub const MAX_SUSPENSION_STRENGTH: i32 = 50;
/// Kinetic stress impact per SU when a tire is mounted.
const STRESS_IMPACT: f32 = 4.0;
/// Sync cadence to clients while active on a sub-level.
const SYNC_TICKS: u32 = 4;

/// How many wheel mounts are currently loaded in memory.
static LOADED: AtomicU32 = AtomicU32::new(0);

/// Whether any wheel mount block entity is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(Ordering::Relaxed) > 0
}

/// Physical parameters for a mountable tire/wheel item.
///
/// Because the registry dump omits NeoForge item data components
/// (`offroad:tire`), these properties are keyed by item registry name for
/// Offroad's tires and Create's wheel blocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TireSpec {
    /// Wheel outer radius in blocks.
    pub radius: f64,
    /// Axle tread width in blocks (used to space the 3 downward raycasts).
    pub width: f64,
    /// Maximum suspension travel length in blocks.
    pub suspension_length: f64,
    /// Longitudinal traction factor.
    pub grip: f32,
    /// Lateral anti-slip traction factor.
    pub lateral_grip: f32,
    /// Maximum friction impulse ratio relative to normal suspension impulse.
    pub max_friction: f32,
}

/// Looks up the tire specification for `item`, or `None` if `item` cannot be
/// mounted on a `WheelMountBlock`.
#[must_use]
pub fn tire_spec(item: &Item) -> Option<TireSpec> {
    Some(match item.registry_key {
        "offroad:small_tire" => TireSpec {
            radius: 0.5,
            width: 0.5,
            suspension_length: 0.5,
            grip: 1.0,
            lateral_grip: 1.2,
            max_friction: 1.5,
        },
        "offroad:tire" => TireSpec {
            radius: 0.75,
            width: 0.625,
            suspension_length: 0.75,
            grip: 1.2,
            lateral_grip: 1.4,
            max_friction: 1.8,
        },
        "offroad:large_tire" => TireSpec {
            radius: 1.0,
            width: 0.75,
            suspension_length: 1.0,
            grip: 1.4,
            lateral_grip: 1.6,
            max_friction: 2.2,
        },
        "offroad:monstrous_tire" => TireSpec {
            radius: 1.5,
            width: 1.0,
            suspension_length: 1.25,
            grip: 1.8,
            lateral_grip: 2.0,
            max_friction: 2.8,
        },
        "offroad:rockcutting_wheel" => TireSpec {
            radius: 1.25,
            width: 0.5,
            suspension_length: 0.75,
            grip: 1.1,
            lateral_grip: 1.2,
            max_friction: 1.6,
        },
        "create:flywheel" => TireSpec {
            radius: 1.25,
            width: 0.5,
            suspension_length: 0.75,
            grip: 0.8,
            lateral_grip: 0.9,
            max_friction: 1.2,
        },
        "create:water_wheel" => TireSpec {
            radius: 0.75,
            width: 0.5,
            suspension_length: 0.6,
            grip: 0.9,
            lateral_grip: 1.0,
            max_friction: 1.3,
        },
        "create:large_water_wheel" => TireSpec {
            radius: 1.25,
            width: 0.5,
            suspension_length: 0.85,
            grip: 1.0,
            lateral_grip: 1.1,
            max_friction: 1.5,
        },
        "create:crushing_wheel" => TireSpec {
            radius: 1.25,
            width: 0.625,
            suspension_length: 0.85,
            grip: 1.1,
            lateral_grip: 1.2,
            max_friction: 1.6,
        },
        "create:mechanical_roller" => TireSpec {
            radius: 0.5,
            width: 0.75,
            suspension_length: 0.5,
            grip: 1.0,
            lateral_grip: 1.1,
            max_friction: 1.4,
        },
        _ => return None,
    })
}

/// Whether `item` is a valid tire for `offroad:wheel_mount`.
#[must_use]
pub fn is_tire(item: &Item) -> bool {
    tire_spec(item).is_some()
}

/// Mutable state held by a [`WheelMountBlockEntity`].
#[derive(Clone)]
pub struct WheelMountState {
    pub tire: ItemStack,
    pub suspension_strength: i32,
    pub steering_angle: f32,
    pub brake: f32,
    pub compression: f32,
    pub roll_angle: f32,
    pub on_ground: bool,
}

impl Default for WheelMountState {
    fn default() -> Self {
        Self {
            tire: ItemStack::EMPTY.clone(),
            suspension_strength: DEFAULT_SUSPENSION_STRENGTH,
            steering_angle: 0.0,
            brake: 0.0,
            compression: 0.0,
            roll_angle: 0.0,
            on_ground: false,
        }
    }
}

/// Block entity for `offroad:wheel_mount`.
pub struct WheelMountBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<WheelMountState>,
    dirty: AtomicBool,
    sync_countdown: AtomicU32,
}

impl Drop for WheelMountBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl WheelMountBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        Self {
            position,
            kinetic: KineticCell::new(KineticData::default()),
            state: Mutex::new(WheelMountState::default()),
            dirty: AtomicBool::new(false),
            sync_countdown: AtomicU32::new(0),
        }
    }

    /// Downcasts a generic block entity to a `WheelMountBlockEntity`.
    #[must_use]
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref::<Self>()
    }

    pub fn lock_state(&self) -> MutexGuard<'_, WheelMountState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Current kinetic speed in RPM.
    #[must_use]
    pub fn speed(&self) -> f32 {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .speed
    }

    /// Returns the equipped tire's physical spec, if any tire is mounted.
    #[must_use]
    pub fn equipped_tire_spec(&self) -> Option<TireSpec> {
        let state = self.lock_state();
        if state.tire.is_empty() {
            None
        } else {
            tire_spec(state.tire.item)
        }
    }

    /// Equips one tire from `stack` if the mount is empty; returns `true` on success.
    pub fn equip_tire(&self, stack: &ItemStack) -> bool {
        if stack.is_empty() || !is_tire(stack.item) {
            return false;
        }
        let mut state = self.lock_state();
        if !state.tire.is_empty() {
            return false;
        }
        state.tire = stack.copy_with_count(1);
        state.compression = 0.0;
        state.on_ground = false;
        self.dirty.store(true, Ordering::Relaxed);
        true
    }

    /// Removes and returns the equipped tire, if any.
    pub fn remove_tire(&self) -> ItemStack {
        let mut state = self.lock_state();
        if state.tire.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        state.compression = 0.0;
        state.on_ground = false;
        self.dirty.store(true, Ordering::Relaxed);
        std::mem::replace(&mut state.tire, ItemStack::EMPTY.clone())
    }

    /// Sets the suspension strength scroll value, clamped to `[1, 50]`.
    pub fn set_suspension_strength(&self, value: i32) {
        let clamped = value.clamp(MIN_SUSPENSION_STRENGTH, MAX_SUSPENSION_STRENGTH);
        let mut state = self.lock_state();
        if state.suspension_strength != clamped {
            state.suspension_strength = clamped;
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Syncs block entity data to chunk watchers and sub-level trackers.
    pub fn tell(&self, world: &World) {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        let mut full = nbt.clone();
        full.put_string("id", WHEEL_MOUNT.to_owned());
        full.put_int("x", self.position.0.x);
        full.put_int("y", self.position.0.y);
        full.put_int("z", self.position.0.z);
        world.add_block_entity_nbt(self.position, &full);
        world.tell_block_entity(self.position, self.get_id(), &nbt);
    }

    /// Called by `world/sublevel/wheel.rs` after each physics step to keep
    /// client-visible compression, steering, and spin up to date.
    pub(crate) fn note_physics_sync(&self, world: &World) {
        if self.sync_countdown.fetch_add(1, Ordering::Relaxed) >= SYNC_TICKS - 1 {
            self.sync_countdown.store(0, Ordering::Relaxed);
            self.tell(world);
        }
    }
}

impl KineticEntity for WheelMountBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        if self.lock_state().tire.is_empty() {
            0.0
        } else {
            STRESS_IMPACT
        }
    }
}

impl BlockEntity for WheelMountBlockEntity {
    fn resource_location(&self) -> &'static str {
        WHEEL_MOUNT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let entity = Self::new(position);
        {
            let mut data = entity
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *data = kinetics::read_nbt(nbt);
        }
        {
            let mut state = entity.lock_state();
            if let Some(tire_nbt) = nbt.get_compound("Tire")
                && let Some(stack) = ItemStack::read_item_stack(tire_nbt)
            {
                state.tire = stack;
            }
            if let Some(strength) = nbt.get_int("ScrollValue") {
                state.suspension_strength =
                    strength.clamp(MIN_SUSPENSION_STRENGTH, MAX_SUSPENSION_STRENGTH);
            }
            if let Some(steering) = nbt.get_float("SteeringAngle") {
                state.steering_angle = steering;
            }
            if let Some(compression) = nbt.get_float("Compression") {
                state.compression = compression;
            }
            if let Some(roll) = nbt.get_float("RollAngle") {
                state.roll_angle = roll;
            }
            if let Some(brake) = nbt.get_float("Braking") {
                state.brake = brake;
            }
        }
        entity
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        {
            let data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics::write_nbt(&data, nbt);
        }
        let state = self.lock_state();
        if !state.tire.is_empty() {
            let mut tire_nbt = NbtCompound::new();
            state.tire.write_item_stack(&mut tire_nbt);
            nbt.put_compound("Tire", tire_nbt);
        }
        nbt.put_int("ScrollValue", state.suspension_strength);
        nbt.put_float("SteeringAngle", state.steering_angle);
        nbt.put_float("Compression", state.compression);
        nbt.put_float("RollAngle", state.roll_angle);
        nbt.put_float("Braking", state.brake);
    }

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
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }

    fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Relaxed);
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

/// Returns the wheel mount block entity at `pos`, if any.
#[must_use]
pub fn wheel_mount_at(world: &World, pos: &BlockPos) -> Option<Arc<WheelMountBlockEntity>> {
    downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Horizontal facing of a `offroad:wheel_mount` state.
#[must_use]
pub fn facing_of(state: BlockStateId) -> Option<BlockDirection> {
    match mods::state_prop(state, "facing")? {
        "north" => Some(BlockDirection::North),
        "south" => Some(BlockDirection::South),
        "west" => Some(BlockDirection::West),
        "east" => Some(BlockDirection::East),
        _ => None,
    }
}

/// Offroad's `WheelMountBlock` (`offroad:wheel_mount`, `HorizontalKineticBlock`).
pub struct WheelMountBlock;

impl BlockMetadata for WheelMountBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("offroad", &[WHEEL_MOUNT])
    }
}

impl BlockBehaviour for WheelMountBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let player_ent = args.player.get_entity();
        let facing = if player_ent.is_sneaking() {
            player_ent.get_horizontal_facing().to_block_direction()
        } else {
            player_ent
                .get_horizontal_facing()
                .opposite()
                .to_block_direction()
        };
        mods::state_with(args.block, &[("facing", direction_name(facing))])
            .map_or(args.block.default_state.id, |state| state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let Some(mount) = wheel_mount_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };

        if !args.item_stack.is_empty() && mount.equip_tire(args.item_stack) {
            if args.player.gamemode.load() != GameMode::Creative {
                args.item_stack.decrement(1);
            }
            args.world.play_sound_fine(
                Sound::BlockMetalPlace,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                0.8,
                1.0,
            );
            kinetics::reset(args.world, args.position);
            mount.tell(args.world);
            return BlockActionResult::Success;
        }

        if args.item_stack.is_empty() {
            let removed = mount.remove_tire();
            if !removed.is_empty() {
                if args.player.gamemode.load() != GameMode::Creative {
                    let mut stack = removed;
                    args.player.inventory.insert_stack_anywhere(&mut stack);
                    if !stack.is_empty() {
                        args.world.drop_stack(args.position, stack);
                    }
                }
                args.world.play_sound_fine(
                    Sound::EntityItemPickup,
                    SoundCategory::Blocks,
                    &args.position.to_centered_f64(),
                    0.6,
                    0.9,
                );
                kinetics::reset(args.world, args.position);
                mount.tell(args.world);
                return BlockActionResult::Success;
            }
        }

        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(mount) = wheel_mount_at(args.world, args.position) else {
            return;
        };
        mount.set_suspension_strength(args.settings.value);
        mount.tell(args.world);
        feedback_sound(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if Block::from_state_id(args.old_state_id).id != args.block.id {
            return;
        }
        let new_block = args.world.get_block(args.position);
        if new_block.id != args.block.id
            && let Some(mount) = wheel_mount_at(args.world, args.position)
        {
            let removed = mount.remove_tire();
            if !removed.is_empty() {
                args.world.drop_stack(args.position, removed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tire_catalog_covers_offroad_and_create_wheels() {
        let fake_item = |name: &'static str| Item {
            id: 0,
            registry_key: name,
            components: &[],
        };
        for name in [
            "offroad:small_tire",
            "offroad:tire",
            "offroad:large_tire",
            "offroad:monstrous_tire",
            "offroad:rockcutting_wheel",
            "create:flywheel",
            "create:water_wheel",
            "create:large_water_wheel",
            "create:crushing_wheel",
            "create:mechanical_roller",
        ] {
            let item = fake_item(name);
            let spec = tire_spec(&item).expect(name);
            assert!(spec.radius > 0.0 && spec.suspension_length > 0.0);
        }
        assert!(tire_spec(&Item::COBBLESTONE).is_none());
    }

    #[test]
    fn wheel_mount_nbt_round_trips_strength_and_angles() {
        let pos = BlockPos::new(1, 2, 3);
        let mount = WheelMountBlockEntity::new(pos);
        mount.set_suspension_strength(25);
        {
            let mut state = mount.lock_state();
            state.steering_angle = 0.25;
            state.compression = 0.4;
            state.roll_angle = 1.5;
            state.brake = 0.5;
        }
        let mut nbt = NbtCompound::new();
        mount.write_nbt(&mut nbt);

        let restored = <WheelMountBlockEntity as BlockEntity>::from_nbt(&nbt, pos);
        let state = restored.lock_state();
        assert_eq!(state.suspension_strength, 25);
        assert!((state.steering_angle - 0.25).abs() < 1.0e-5);
        assert!((state.compression - 0.4).abs() < 1.0e-5);
        assert!((state.roll_angle - 1.5).abs() < 1.0e-5);
        assert!((state.brake - 0.5).abs() < 1.0e-5);
    }
}
