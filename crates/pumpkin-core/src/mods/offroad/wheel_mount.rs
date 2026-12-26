//! Offroad's wheel mount (`offroad:wheel_mount`): a `HorizontalKineticBlock`
//! holding one tire item (`OffroadDataComponents.TIRE` catalog), with a scroll
//! value box for suspension strength (5..=180, default 10) and kinetic drive
//! from the back face.
//!
//! Ported from `O:content.blocks.wheel_mount` (`WheelMountBlock`,
//! `WheelMountBlockEntity`, `TireLike`). Sub-level suspension, steering,
//! braking, and traction impulses run in `world/sublevel/wheel.rs`.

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

use crate::block::blocks::redstone::get_redstone_power;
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

/// `WheelMountBlockEntity.addBehaviours`: default 10, `between(5, 180)`.
pub const DEFAULT_SUSPENSION_STRENGTH: i32 = 10;
pub const MIN_SUSPENSION_STRENGTH: i32 = 5;
pub const MAX_SUSPENSION_STRENGTH: i32 = 180;
/// `OffroadBlocks.WHEEL_MOUNT`: `OffroadStress.setImpact(16.0)`.
const STRESS_IMPACT: f32 = 16.0;

/// How many wheel mounts are currently loaded in memory.
static LOADED: AtomicU32 = AtomicU32::new(0);

/// Whether any wheel mount block entity is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(Ordering::Relaxed) > 0
}

/// Physical parameters matching `dev.ryanhcode.offroad.content.components.TireLike`.
///
/// Because the registry dump omits NeoForge item data components
/// (`offroad:tire`), these constants mirror `TireLike` keyed by item key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TireSpec {
    /// `TireLike.radius()` in blocks.
    pub radius: f64,
    /// `TireLike.minimumFriction()`.
    pub minimum_friction: f64,
}

/// Looks up the `TireLike` specification for `item`, or `None` if `item`
/// cannot be mounted on a `WheelMountBlock`.
#[must_use]
pub fn tire_spec(item: &Item) -> Option<TireSpec> {
    let radius = match item.registry_key {
        "offroad:small_tire" => 12.0 / 16.0,
        "offroad:tire" => 15.5 / 16.0,
        "offroad:large_tire" => 20.0 / 16.0,
        "offroad:monstrous_tire" => 2.0,
        "offroad:rockcutting_wheel" => 0.8,
        "create:crushing_wheel" | "create:water_wheel" => 1.0,
        "create:flywheel" => 22.0 / 16.0,
        "create:large_water_wheel" => 39.0 / 16.0,
        "create:mechanical_roller" => 0.7,
        _ => return None,
    };
    Some(TireSpec {
        radius,
        minimum_friction: 0.0,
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
    pub current_stack: ItemStack,
    pub suspension_strength: i32,
    pub steering_signal: i32,
    pub steering_signal_left: i32,
    pub steering_signal_right: i32,
    pub chasing_yaw: f64,
    pub extension: f64,
}

impl Default for WheelMountState {
    fn default() -> Self {
        Self {
            current_stack: ItemStack::EMPTY.clone(),
            suspension_strength: DEFAULT_SUSPENSION_STRENGTH,
            steering_signal: 0,
            steering_signal_left: 0,
            steering_signal_right: 0,
            chasing_yaw: 0.0,
            extension: 0.5,
        }
    }
}

/// Reads the directional redstone signal fed into `pos` from neighbor `pos + side`.
fn signal_from_side(world: &World, pos: &BlockPos, side: BlockDirection) -> i32 {
    let neighbor_pos = pos.offset(side.to_offset());
    let (block, state) = world.get_block_and_state(&neighbor_pos);
    i32::from(get_redstone_power(block, state, world, &neighbor_pos, side))
}

/// Block entity for `offroad:wheel_mount`.
pub struct WheelMountBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<WheelMountState>,
    dirty: AtomicBool,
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
        if state.current_stack.is_empty() {
            None
        } else {
            tire_spec(state.current_stack.item)
        }
    }

    /// Swaps the held tire stack (`WheelMountBlock.switchStacks`): equips 1 of
    /// `incoming` (or clears if empty) and returns the previous stack.
    pub fn swap_tire(&self, incoming: &ItemStack) -> ItemStack {
        let mut state = self.lock_state();
        let next = if incoming.is_empty() {
            ItemStack::EMPTY.clone()
        } else {
            incoming.copy_with_count(1)
        };
        self.dirty.store(true, Ordering::Relaxed);
        std::mem::replace(&mut state.current_stack, next)
    }

    /// Removes and returns the equipped tire, if any.
    pub fn remove_tire(&self) -> ItemStack {
        let mut state = self.lock_state();
        if state.current_stack.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        self.dirty.store(true, Ordering::Relaxed);
        std::mem::replace(&mut state.current_stack, ItemStack::EMPTY.clone())
    }

    /// Sets the suspension strength scroll value, clamped to `[5, 180]`.
    pub fn set_suspension_strength(&self, value: i32) {
        let clamped = value.clamp(MIN_SUSPENSION_STRENGTH, MAX_SUSPENSION_STRENGTH);
        let mut state = self.lock_state();
        if state.suspension_strength != clamped {
            state.suspension_strength = clamped;
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// `WheelMountBlockEntity.write(..., clientPacket = true)`: exact client
    /// NBT layout expected by `WheelMountBlockEntity.read` and `WheelMountRenderer`.
    fn write_nbt_inner(&self, nbt: &mut NbtCompound, client_packet: bool) {
        {
            let data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics::write_nbt(&data, nbt);
        }
        let state = self.lock_state();
        // `tag.put("CurrentStack", this.getHeldItem().saveOptional(registries))`
        let mut stack_nbt = NbtCompound::new();
        if !state.current_stack.is_empty() {
            state.current_stack.write_item_stack(&mut stack_nbt);
        }
        nbt.put_compound("CurrentStack", stack_nbt);
        // `ScrollValueBehaviour.write`
        nbt.put_int("ScrollValue", state.suspension_strength);
        if client_packet {
            nbt.put_int("SteeringSignalStrength", state.steering_signal);
            nbt.put_int("SteeringSignalStrengthLeft", state.steering_signal_left);
            nbt.put_int("SteeringSignalStrengthRight", state.steering_signal_right);
        }
    }

    /// Syncs block entity data to chunk watchers and sub-level trackers.
    pub fn tell(&self, world: &World) {
        let mut client_nbt = NbtCompound::new();
        self.write_nbt_inner(&mut client_nbt, true);
        let mut disk_nbt = NbtCompound::new();
        self.write_nbt_inner(&mut disk_nbt, false);
        disk_nbt.put_string("id", WHEEL_MOUNT.to_owned());
        disk_nbt.put_int("x", self.position.0.x);
        disk_nbt.put_int("y", self.position.0.y);
        disk_nbt.put_int("z", self.position.0.z);
        world.add_block_entity_nbt(self.position, &disk_nbt);
        world.tell_block_entity(self.position, self.get_id(), &client_nbt);
    }

    /// `WheelMountBlockEntity.getSteeringSignal` + `computeYaw` chasing step.
    fn update_steering(&self, world: &World) {
        let state_id = world.get_block_state_id(&self.position);
        let Some(facing) = facing_of(state_id) else {
            return;
        };
        let d1 = facing.rotate_clockwise();
        let d2 = facing.rotate_counter_clockwise();
        let signal_left = signal_from_side(world, &self.position, d1);
        let signal_right = signal_from_side(world, &self.position, d2);
        let signal = signal_left - signal_right;

        let target_yaw = if signal == 0 {
            0.0
        } else {
            -f64::from(signal) / 15.0 * std::f64::consts::FRAC_PI_4 * (30.0 / 45.0)
        };

        let send_data = {
            let mut st = self.lock_state();
            let changed = signal != st.steering_signal
                || signal_left != st.steering_signal_left
                || signal_right != st.steering_signal_right;
            st.steering_signal = signal;
            st.steering_signal_left = signal_left;
            st.steering_signal_right = signal_right;
            st.chasing_yaw += (target_yaw - st.chasing_yaw) * 0.4;
            changed
        };
        if send_data {
            self.tell(world);
        }
    }
}

impl KineticEntity for WheelMountBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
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
            if let Some(stack_nbt) = nbt.get_compound("CurrentStack")
                && let Some(stack) = ItemStack::read_item_stack(stack_nbt)
            {
                state.current_stack = stack;
            }
            if let Some(strength) = nbt.get_int("ScrollValue") {
                state.suspension_strength =
                    strength.clamp(MIN_SUSPENSION_STRENGTH, MAX_SUSPENSION_STRENGTH);
            }
        }
        entity
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_nbt_inner(nbt, false);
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
        self.update_steering(world);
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
        self.write_nbt_inner(&mut nbt, true);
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

    /// `WheelMountBlock.useItemOn`: only the `facing` face and `DOWN` accept
    /// tire insertion, swapping, or removal; other faces fall through (allowing
    /// the suspension scroll value box on top and wrench on sides).
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let state_id = args.world.get_block_state_id(args.position);
        let Some(facing) = facing_of(state_id) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if *args.hit.face != facing && *args.hit.face != BlockDirection::Down {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if !args.item_stack.is_empty() && !is_tire(args.item_stack.item) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(mount) = wheel_mount_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };

        let incoming_empty = args.item_stack.is_empty();
        let old_stack = mount.swap_tire(args.item_stack);
        if incoming_empty && old_stack.is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }

        if !incoming_empty && args.player.gamemode.load() != GameMode::Creative {
            args.item_stack.decrement(1);
            let hand = if matches!(
                args.equipment_slot,
                pumpkin_data::data_component_impl::EquipmentSlot::OffHand(_)
            ) {
                pumpkin_util::Hand::Left
            } else {
                pumpkin_util::Hand::Right
            };
            let slot_idx = if matches!(hand, pumpkin_util::Hand::Right) {
                args.player.inventory.get_selected_slot() as usize
            } else {
                pumpkin_inventory::player::player_inventory::PlayerInventory::OFF_HAND_SLOT
            };
            args.player
                .inventory
                .set_stack_in_hand(hand, args.item_stack.clone());
            args.player
                .sync_hand_slot(slot_idx, args.item_stack.clone());
        }
        if !old_stack.is_empty() {
            let mut returned = old_stack.clone();
            args.player.inventory.insert_stack_anywhere(&mut returned);
            if !returned.is_empty() {
                args.world.drop_stack(args.position, returned);
            }
        }

        let pitch = 0.8 + rand::random::<f32>() * 0.4;
        let sound = if !old_stack.is_empty() && incoming_empty {
            Sound::EntityItemPickup
        } else {
            Sound::EntityItemFrameAddItem
        };
        args.world.play_sound_fine(
            sound,
            SoundCategory::Players,
            &args.position.to_centered_f64(),
            0.75,
            pitch,
        );
        mount.tell(args.world);
        BlockActionResult::Success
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
                let drop_pos = facing_of(args.old_state_id)
                    .map_or(*args.position, |f| args.position.offset(f.to_offset()));
                args.world.drop_stack(&drop_pos, removed);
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
        for (name, expected_radius) in [
            ("offroad:small_tire", 12.0 / 16.0),
            ("offroad:tire", 15.5 / 16.0),
            ("offroad:large_tire", 20.0 / 16.0),
            ("offroad:monstrous_tire", 2.0),
            ("offroad:rockcutting_wheel", 0.8),
            ("create:flywheel", 22.0 / 16.0),
            ("create:water_wheel", 1.0),
            ("create:large_water_wheel", 39.0 / 16.0),
            ("create:crushing_wheel", 1.0),
            ("create:mechanical_roller", 0.7),
        ] {
            let item = fake_item(name);
            let spec = tire_spec(&item).expect(name);
            assert!((spec.radius - expected_radius).abs() < 1.0e-6, "{name}");
        }
        assert!(tire_spec(&Item::COBBLESTONE).is_none());
    }

    #[test]
    fn wheel_mount_nbt_uses_offroad_client_keys() {
        let pos = BlockPos::new(1, 2, 3);
        let mount = WheelMountBlockEntity::new(pos);
        mount.set_suspension_strength(120);
        {
            let mut st = mount.lock_state();
            st.steering_signal = 5;
            st.steering_signal_left = 10;
            st.steering_signal_right = 5;
        }
        let client_nbt = mount.chunk_data_nbt().expect("client nbt");
        assert!(client_nbt.get_compound("CurrentStack").is_some());
        assert_eq!(client_nbt.get_int("ScrollValue"), Some(120));
        assert_eq!(client_nbt.get_int("SteeringSignalStrength"), Some(5));
        assert_eq!(client_nbt.get_int("SteeringSignalStrengthLeft"), Some(10));
        assert_eq!(client_nbt.get_int("SteeringSignalStrengthRight"), Some(5));

        let mut disk_nbt = NbtCompound::new();
        mount.write_nbt(&mut disk_nbt);
        let restored = <WheelMountBlockEntity as BlockEntity>::from_nbt(&disk_nbt, pos);
        assert_eq!(restored.lock_state().suspension_strength, 120);
    }
}
