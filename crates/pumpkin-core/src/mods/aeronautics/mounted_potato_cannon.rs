//! Aeronautics' mounted potato cannon (`aeronautics:mounted_potato_cannon`):
//! a `DirectionalAxisKineticBlock` with a 1-slot (max 16) ammo container that
//! charges from kinetic RPM (`CHARGING -> CHARGED -> FIRING`), renders its
//! loaded potato and bellows on clients, and fires 2x-damage
//! `create:potato_projectile` volleys when redstone-powered and unblocked.
//!
//! Ported from `A:content.blocks.mounted_potato_cannon` (Create: Aeronautics
//! for 1.21.1, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_inventory::{Clearable, Inventory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::aeronautics::{flag, with_props};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::logistics::inventory::downcast_block_entity;
use crate::mods::create::potato_cannon::{self, PotatoAmmo};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::simulated::directional_axis;
use crate::world::World;

/// Block & block entity ID in the pack dump.
pub const MOUNTED_POTATO_CANNON: &str = "aeronautics:mounted_potato_cannon";

/// `MountedPotatoCannonInventory`: single slot holding up to 16 ammo items.
const MAX_AMMO_COUNT: u8 = 16;
/// Kinetic stress impact when attached to a shaft network.
const STRESS_IMPACT: f32 = 4.0;
/// `AeroConfig.server().physics.mountedPotatoCannonMagnitude` default.
const RECOIL_MAGNITUDE_DEFAULT: f32 = 2.0;

/// `MountedPotatoCannonBlockEntity.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CannonState {
    Charging,
    Charged,
    Firing,
}

impl CannonState {
    const fn nbt_name(self) -> &'static str {
        match self {
            Self::Charging => "CHARGING",
            Self::Charged => "CHARGED",
            Self::Firing => "FIRING",
        }
    }

    fn from_nbt_name(name: &str) -> Self {
        match name {
            "CHARGED" => Self::Charged,
            "FIRING" => Self::Firing,
            _ => Self::Charging,
        }
    }
}

/// Single-slot (max 16) inventory matching `MountedPotatoCannonInventory` /
/// `SingleSlotContainer` (`"inventory": { "index": 0, "item": ... }`).
pub struct CannonAmmoInventory {
    stack: Mutex<ItemStack>,
    dirty: AtomicBool,
}

impl CannonAmmoInventory {
    #[must_use]
    pub fn new() -> Self {
        Self {
            stack: Mutex::new(ItemStack::EMPTY.clone()),
            dirty: AtomicBool::new(false),
        }
    }

    /// Inserts up to `MAX_AMMO_COUNT` matching valid ammo items, returning the
    /// number actually inserted.
    pub fn insert_ammo(&self, incoming: &ItemStack) -> u8 {
        if incoming.is_empty() || !potato_cannon::is_ammo(incoming.item) {
            return 0;
        }
        let mut slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let limit = MAX_AMMO_COUNT.min(incoming.get_max_stack_size());
        if slot.is_empty() {
            let take = incoming.item_count.min(limit);
            *slot = incoming.copy_with_count(take);
            self.dirty.store(true, Ordering::Relaxed);
            return take;
        }
        if slot.item.id == incoming.item.id && slot.item_count < limit {
            let take = (limit - slot.item_count).min(incoming.item_count);
            slot.increment(take);
            self.dirty.store(true, Ordering::Relaxed);
            return take;
        }
        0
    }

    /// Swaps the current stack with up to `MAX_AMMO_COUNT` of `incoming` (when
    /// `incoming` is valid ammo of a different type), returning `(old, inserted)`.
    pub fn swap_ammo(&self, incoming: &ItemStack) -> Option<(ItemStack, u8)> {
        if incoming.is_empty() || !potato_cannon::is_ammo(incoming.item) {
            return None;
        }
        let mut slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.item.id == incoming.item.id {
            return None;
        }
        let take = incoming
            .item_count
            .min(MAX_AMMO_COUNT.min(incoming.get_max_stack_size()));
        let old = std::mem::replace(&mut *slot, incoming.copy_with_count(take));
        self.dirty.store(true, Ordering::Relaxed);
        Some((old, take))
    }

    /// Peeks the current ammo type without consuming.
    #[must_use]
    pub fn peek_ammo(&self) -> Option<(&'static pumpkin_data::item::Item, PotatoAmmo)> {
        let slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_empty() {
            return None;
        }
        potato_cannon::ammo_for_item(slot.item).map(|ammo| (slot.item, ammo))
    }

    /// Consumes 1 ammo item and returns `(item, ammo)`.
    pub fn take_one_ammo(&self) -> Option<(&'static pumpkin_data::item::Item, PotatoAmmo)> {
        let mut slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_empty() {
            return None;
        }
        let ammo = potato_cannon::ammo_for_item(slot.item)?;
        let item = slot.item;
        slot.decrement(1);
        self.dirty.store(true, Ordering::Relaxed);
        Some((item, ammo))
    }

    pub fn take_all(&self) -> ItemStack {
        let mut slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        self.dirty.store(true, Ordering::Relaxed);
        std::mem::replace(&mut *slot, ItemStack::EMPTY.clone())
    }

    /// Comparator level `0..=15` proportional to slot fullness (`max 16`).
    #[must_use]
    pub fn comparator_output(&self) -> u8 {
        let slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_empty() {
            return 0;
        }
        let ratio = f32::from(slot.item_count) / f32::from(MAX_AMMO_COUNT);
        (ratio * 14.0).floor() as u8 + 1
    }

    /// `ContainerSlot.write`: `{ index: 0, item?: <ItemStack> }`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let slot = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut slot_tag = NbtCompound::new();
        slot_tag.put_int("index", 0);
        if !slot.is_empty() {
            let mut item_nbt = NbtCompound::new();
            slot.write_item_stack(&mut item_nbt);
            slot_tag.put_compound("item", item_nbt);
        }
        nbt.put_compound("inventory", slot_tag);
    }

    fn read_nbt(&self, nbt: &NbtCompound) {
        let Some(slot_tag) = nbt.get_compound("inventory") else {
            return;
        };
        let next = slot_tag
            .get_compound("item")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        *self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }
}

impl Default for CannonAmmoInventory {
    fn default() -> Self {
        Self::new()
    }
}

impl Clearable for CannonAmmoInventory {
    fn clear(&self) {
        *self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ItemStack::EMPTY.clone();
        self.dirty.store(true, Ordering::Relaxed);
    }
}

impl Inventory for CannonAmmoInventory {
    fn size(&self) -> usize {
        1
    }

    fn is_empty(&self) -> bool {
        self.stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        if slot != 0 {
            return ItemStack::EMPTY.clone();
        }
        self.stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        if slot != 0 {
            return ItemStack::EMPTY.clone();
        }
        self.take_all()
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        if slot != 0 || amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let mut entry = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entry.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let taken = entry.split(amount);
        self.dirty.store(true, Ordering::Relaxed);
        taken
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        if slot != 0 {
            return;
        }
        let clamped = if stack.is_empty() {
            stack
        } else {
            stack.copy_with_count(stack.item_count.min(MAX_AMMO_COUNT))
        };
        *self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = clamped;
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn get_max_count_per_stack(&self) -> u8 {
        MAX_AMMO_COUNT
    }

    fn is_valid_slot_for(&self, slot: usize, stack: &ItemStack) -> bool {
        slot == 0 && (stack.is_empty() || potato_cannon::is_ammo(stack.item))
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Internal runtime state synced to clients (`MountedPotatoCannonBlockEntity`).
struct RuntimeState {
    current_state: CannonState,
    charge_timer: f32,
    initial_ammo_reload_ticks: i32,
    barrel_timer: i32,
    item_timer: i32,
    item_rotation_id: i32,
    needs_client_update: bool,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            current_state: CannonState::Charging,
            charge_timer: 0.0,
            initial_ammo_reload_ticks: -1,
            barrel_timer: 100,
            item_timer: 20,
            item_rotation_id: -1,
            needs_client_update: false,
        }
    }
}

/// Block entity for `aeronautics:mounted_potato_cannon`.
pub struct MountedPotatoCannonBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    ammo: Arc<CannonAmmoInventory>,
    runtime: Mutex<RuntimeState>,
    dirty: AtomicBool,
}

impl MountedPotatoCannonBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: KineticCell::new(KineticData::default()),
            ammo: Arc::new(CannonAmmoInventory::new()),
            runtime: Mutex::new(RuntimeState::default()),
            dirty: AtomicBool::new(false),
        }
    }

    fn speed(&self) -> f32 {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .speed
    }

    /// `MountedPotatoCannonBlockEntity.resetAndUpdate`: called whenever the
    /// loaded ammo stack changes.
    pub fn reset_and_update(&self, world: &World) {
        let reload = self
            .ammo
            .peek_ammo()
            .map_or(-1, |(_, ammo)| ammo.reload_ticks);
        {
            let mut rt = self
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.current_state = CannonState::Charging;
            rt.charge_timer = 0.0;
            rt.item_timer = 0;
            rt.initial_ammo_reload_ticks = reload;
            rt.item_rotation_id = if reload != -1 {
                (rand::random::<u32>() % 10_000) as i32
            } else {
                -1
            };
            rt.needs_client_update = true;
        }
        self.dirty.store(true, Ordering::Relaxed);
        self.tell(world);
    }

    fn write_nbt_inner(&self, nbt: &mut NbtCompound, client_packet: bool) {
        {
            let data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics::write_nbt(&data, nbt);
        }
        self.ammo.write_nbt(nbt);
        let mut rt = self
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("ItemRotationID", rt.item_rotation_id);
        nbt.put_int("ItemTimer", rt.item_timer);
        nbt.put_float("ChargeTimer", rt.charge_timer);
        nbt.put_string("State", rt.current_state.nbt_name().to_owned());
        nbt.put_int("BarrelTimer", rt.barrel_timer);
        if client_packet {
            nbt.put_bool("NeedsUpdate", rt.needs_client_update);
            rt.needs_client_update = false;
        }
    }

    /// Syncs block entity data to chunk watchers and sub-level trackers.
    pub fn tell(&self, world: &World) {
        let mut client_nbt = NbtCompound::new();
        self.write_nbt_inner(&mut client_nbt, true);
        let mut disk_nbt = NbtCompound::new();
        self.write_nbt_inner(&mut disk_nbt, false);
        disk_nbt.put_string("id", MOUNTED_POTATO_CANNON.to_owned());
        disk_nbt.put_int("x", self.position.0.x);
        disk_nbt.put_int("y", self.position.0.y);
        disk_nbt.put_int("z", self.position.0.z);
        world.add_block_entity_nbt(self.position, &disk_nbt);
        world.tell_block_entity(self.position, self.get_id(), &client_nbt);
    }

    /// Executes the shot at the end of the 2-tick `FIRING` windup.
    fn fire_shot(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = directional_axis::facing(state) else {
            return;
        };
        let Some((ammo_item, mut ammo)) = self.ammo.take_one_ammo() else {
            return;
        };
        // `aeronautics$setDamageMultiplier(2)`
        ammo.damage *= 2.0;

        let offset = facing.to_offset();
        let local_dir = Vector3::new(f64::from(offset.x), f64::from(offset.y), f64::from(offset.z));
        // `getBarrelPos`: center + aiming * 1.2
        let local_muzzle = self.position.to_centered_f64() + local_dir * 1.2;
        let launch_speed = f64::from(ammo.velocity_multiplier) * 2.0;

        let (origin, direction, inherited_velocity) = {
            let mut sublevels = world.lock_sublevels();
            if let Some(sub_id) = sublevels.containing(&self.position) {
                let world_origin = sublevels
                    .parked_to_world(local_muzzle)
                    .unwrap_or(local_muzzle);
                let world_dir = sublevels
                    .orientation_of(sub_id)
                    .map_or(local_dir, |q| crate::world::sublevel::rotate(q, local_dir));
                let body_vel = sublevels
                    .velocity_of(sub_id)
                    .map_or_else(Vector3::default, |v| v * 0.05);
                let recoil_mag = (f32::from(ammo.split.max(1)) / 2.0) * RECOIL_MAGNITUDE_DEFAULT;
                let impulse = [
                    (-world_dir.x as f32) * recoil_mag,
                    (-world_dir.y as f32) * recoil_mag,
                    (-world_dir.z as f32) * recoil_mag,
                ];
                sublevels.shove(
                    sub_id,
                    [
                        world_origin.x as f32,
                        world_origin.y as f32,
                        world_origin.z as f32,
                    ],
                    impulse,
                );
                (world_origin, world_dir, body_vel)
            } else {
                (local_muzzle, local_dir, Vector3::default())
            }
        };

        potato_cannon::fire_volley(
            world,
            origin,
            direction,
            inherited_velocity,
            launch_speed,
            None,
            ammo_item,
            ammo,
            0.0,
        );
        play_named_sound(
            world,
            "create:fwoomp",
            pumpkin_data::sound::SoundCategory::Blocks,
            &origin,
            1.0,
            ammo.sound_pitch + rand::random::<f32>() * 0.2,
            None,
        );

        let next_reload = self
            .ammo
            .peek_ammo()
            .map_or(-1, |(_, next)| next.reload_ticks);
        {
            let mut rt = self
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.current_state = CannonState::Charging;
            rt.item_timer = 0;
            rt.charge_timer = 0.0;
            rt.initial_ammo_reload_ticks = next_reload;
            rt.needs_client_update = true;
        }
        self.dirty.store(true, Ordering::Relaxed);
        world.update_neighbors(&self.position, None);
        self.tell(world);
    }
}

impl KineticEntity for MountedPotatoCannonBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for MountedPotatoCannonBlockEntity {
    fn resource_location(&self) -> &'static str {
        MOUNTED_POTATO_CANNON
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
        entity.ammo.read_nbt(nbt);
        let reload = entity
            .ammo
            .peek_ammo()
            .map_or(-1, |(_, ammo)| ammo.reload_ticks);
        {
            let mut rt = entity
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rt.initial_ammo_reload_ticks = reload;
            if let Some(v) = nbt.get_float("ChargeTimer") {
                rt.charge_timer = v;
            }
            if let Some(v) = nbt.get_int("BarrelTimer") {
                rt.barrel_timer = v;
            }
            if let Some(v) = nbt.get_int("ItemRotationID") {
                rt.item_rotation_id = v;
            }
            if let Some(v) = nbt.get_int("ItemTimer") {
                rt.item_timer = v;
            }
            if let Some(s) = nbt.get_string("State") {
                rt.current_state = CannonState::from_nbt_name(s);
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

        // Sync inventory mutations from hoppers/funnels/chutes.
        if self.ammo.dirty.swap(false, Ordering::Relaxed) {
            self.reset_and_update(world);
        }

        let state = world.get_block_state_id(&self.position);
        let Some(facing) = directional_axis::facing(state) else {
            return;
        };
        let blocked = is_barrel_blocked(world, &self.position, facing);
        if blocked != flag(state, "blocked") {
            let block = Block::from_state_id(state);
            let next = with_props(
                block,
                state,
                &[("blocked", if blocked { "true" } else { "false" })],
            );
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
        }

        let powered = flag(state, "powered");
        let front_is_mangrove_trapdoor = world
            .get_block(&self.position.offset(facing.to_offset()))
            .id
            == Block::MANGROVE_TRAPDOOR.id;
        let internal_blocked = blocked && !front_is_mangrove_trapdoor;
        let rpm = self.speed().abs();

        let (should_fire, sync_now) = {
            let mut rt = self
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if rt.item_timer < 20 {
                rt.item_timer += 1;
            }
            if rt.barrel_timer < 100 {
                rt.barrel_timer += 1;
            }
            let mut should_fire = false;
            let mut sync_now = false;
            match rt.current_state {
                CannonState::Charging => {
                    if rt.initial_ammo_reload_ticks > 0 && rpm > 0.0 {
                        let charge_speed = rpm / (64.0 * rt.initial_ammo_reload_ticks as f32);
                        rt.charge_timer = (rt.charge_timer + charge_speed).min(1.0);
                        if rt.charge_timer >= 1.0 {
                            rt.current_state = CannonState::Charged;
                            sync_now = true;
                        }
                    }
                }
                CannonState::Charged => {
                    if !internal_blocked && powered {
                        rt.current_state = CannonState::Firing;
                        rt.barrel_timer = 0;
                        sync_now = true;
                    }
                }
                CannonState::Firing => {
                    if rt.barrel_timer > 2 {
                        should_fire = true;
                    }
                }
            }
            (should_fire, sync_now)
        };

        if sync_now {
            self.tell(world);
        }
        if should_fire {
            self.fire_shot(world);
        }
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn get_inventory(self: Arc<Self>) -> Option<Arc<dyn Inventory>> {
        Some(Arc::clone(&self.ammo) as Arc<dyn Inventory>)
    }

    fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed) || self.ammo.dirty.load(Ordering::Relaxed)
    }

    fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Relaxed);
        self.ammo.dirty.store(false, Ordering::Relaxed);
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

/// Returns the mounted potato cannon block entity at `pos`, if any.
#[must_use]
pub fn cannon_at(world: &World, pos: &BlockPos) -> Option<Arc<MountedPotatoCannonBlockEntity>> {
    downcast_block_entity(&world.get_block_entity(pos)?)
}

fn is_barrel_blocked(world: &World, pos: &BlockPos, facing: BlockDirection) -> bool {
    let front = pos.offset(facing.to_offset());
    let state = world.get_block_state(&front);
    !state.is_air() && !state.replaceable()
}

/// Aeronautics' `MountedPotatoCannonBlock`.
pub struct MountedPotatoCannonBlock;

impl BlockMetadata for MountedPotatoCannonBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("aeronautics", &[MOUNTED_POTATO_CANNON])
    }
}

impl BlockBehaviour for MountedPotatoCannonBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let player_ent = args.player.get_entity();
        let facing = if player_ent.is_sneaking() {
            args.direction.opposite()
        } else {
            let (_, pitch) = args.player.rotation();
            if pitch < -45.0 {
                BlockDirection::Down
            } else if pitch > 45.0 {
                BlockDirection::Up
            } else {
                player_ent
                    .get_horizontal_facing()
                    .opposite()
                    .to_block_direction()
            }
        };
        let base = directional_axis::placed(
            args.block,
            facing,
            player_ent.get_horizontal_facing(),
            player_ent.is_sneaking(),
        )
        .map_or(args.block.default_state.id, |state| state.id);
        let powered = block_receives_redstone_power(args.world, args.position);
        let blocked = is_barrel_blocked(args.world, args.position, facing);
        with_props(
            args.block,
            base,
            &[
                ("powered", if powered { "true" } else { "false" }),
                ("blocked", if blocked { "true" } else { "false" }),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let Some(facing) = directional_axis::facing(state) else {
            return;
        };
        let powered = block_receives_redstone_power(args.world, args.position);
        let blocked = is_barrel_blocked(args.world, args.position, facing);
        let next = with_props(
            args.block,
            state,
            &[
                ("powered", if powered { "true" } else { "false" }),
                ("blocked", if blocked { "true" } else { "false" }),
            ],
        );
        if next != state {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
        if let Some(cannon) = cannon_at(args.world, args.position) {
            cannon.tell(args.world);
        }
    }

    /// `MountedPotatoCannonBlock.useItemOn`: insert up to 16 matching ammo,
    /// swap for a different ammo type, or extract with empty hand.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let Some(cannon) = cannon_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };

        if args.item_stack.is_empty() {
            if cannon.ammo.is_empty() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            let taken = cannon.ammo.take_all();
            if !taken.is_empty() {
                let mut stack = taken;
                args.player.inventory.insert_stack_anywhere(&mut stack);
                if !stack.is_empty() {
                    args.world.drop_stack(args.position, stack);
                }
                cannon.reset_and_update(args.world);
                args.world.update_neighbors(args.position, None);
                return BlockActionResult::Success;
            }
            return BlockActionResult::PassToDefaultBlockAction;
        }

        if potato_cannon::is_ammo(args.item_stack.item) {
            let sync_hand = |stack: &ItemStack| {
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
                args.player.inventory.set_stack_in_hand(hand, stack.clone());
                args.player.sync_hand_slot(slot_idx, stack.clone());
            };
            let inserted = cannon.ammo.insert_ammo(args.item_stack);
            if inserted > 0 {
                if args.player.gamemode.load() != GameMode::Creative {
                    args.item_stack.decrement(inserted);
                    sync_hand(args.item_stack);
                }
                cannon.reset_and_update(args.world);
                args.world.update_neighbors(args.position, None);
                return BlockActionResult::Success;
            }
            if let Some((old, swapped)) = cannon.ammo.swap_ammo(args.item_stack) {
                if args.player.gamemode.load() != GameMode::Creative {
                    args.item_stack.decrement(swapped);
                    sync_hand(args.item_stack);
                }
                if !old.is_empty() {
                    let mut returned = old;
                    args.player.inventory.insert_stack_anywhere(&mut returned);
                    if !returned.is_empty() {
                        args.world.drop_stack(args.position, returned);
                    }
                }
                cannon.reset_and_update(args.world);
                args.world.update_neighbors(args.position, None);
                return BlockActionResult::Success;
            }
        }

        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        cannon_at(args.world, args.position).map(|cannon| cannon.ammo.comparator_output())
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if Block::from_state_id(args.old_state_id).id != args.block.id {
            return;
        }
        let new_block = args.world.get_block(args.position);
        if new_block.id != args.block.id
            && let Some(cannon) = cannon_at(args.world, args.position)
        {
            let taken = cannon.ammo.take_all();
            if !taken.is_empty() {
                args.world.drop_stack(args.position, taken);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::item::Item;

    #[test]
    fn cannon_ammo_inventory_matches_single_slot_container_nbt() {
        let inv = CannonAmmoInventory::new();
        let stone = ItemStack::new(4, &Item::COBBLESTONE);
        assert_eq!(inv.insert_ammo(&stone), 0);
        assert!(inv.is_empty());
        assert_eq!(inv.comparator_output(), 0);

        let potatoes = ItemStack::new(32, &Item::POTATO);
        assert_eq!(inv.insert_ammo(&potatoes), 16);
        assert_eq!(inv.get_stack(0).item_count, 16);
        assert_eq!(inv.comparator_output(), 15);

        let mut nbt = NbtCompound::new();
        inv.write_nbt(&mut nbt);
        let slot_nbt = nbt.get_compound("inventory").expect("inventory tag");
        assert_eq!(slot_nbt.get_int("index"), Some(0));
        assert!(slot_nbt.get_compound("item").is_some());

        let restored = CannonAmmoInventory::new();
        restored.read_nbt(&nbt);
        assert_eq!(restored.get_stack(0).item_count, 16);
        assert_eq!(restored.get_stack(0).item.id, Item::POTATO.id);

        let (item, ammo) = restored.take_one_ammo().expect("takes potato");
        assert_eq!(item.id, Item::POTATO.id);
        assert_eq!(ammo.damage, 5.0);
        assert_eq!(restored.get_stack(0).item_count, 15);
    }
}
