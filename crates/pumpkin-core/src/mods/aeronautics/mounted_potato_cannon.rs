//! Aeronautics' mounted potato cannon (`aeronautics:mounted_potato_cannon`):
//! a directional kinetic block holding potato cannon ammunition and firing
//! `create:potato_projectile` shots when powered by redstone, in the world or
//! mounted on a moving sub-level with recoil.
//!
//! Ported from `A:content.blocks.mounted_potato_cannon` (Create: Aeronautics
//! for 1.21.1, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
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
use crate::mods::create::logistics::inventory::{self, downcast_block_entity};
use crate::mods::create::potato_cannon::{self, PotatoAmmo};
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis;
use crate::world::World;

/// Block & block entity ID in the pack dump.
pub const MOUNTED_POTATO_CANNON: &str = "aeronautics:mounted_potato_cannon";

/// Kinetic stress impact when attached to a shaft network.
const STRESS_IMPACT: f32 = 4.0;
/// Number of ammo slots inside a mounted potato cannon.
const AMMO_SLOTS: usize = 9;
/// Base projectile launch speed (blocks/tick).
const BASE_LAUNCH_SPEED: f64 = 1.6;
/// Recoil impulse factor applied to the sub-level when mounted on a craft.
const SUBLEVEL_RECOIL: f32 = 1.5;

/// Hopper/funnel/chute-compatible ammo inventory that only accepts valid
/// potato cannon ammunition.
pub struct CannonAmmoInventory {
    slots: Mutex<[ItemStack; AMMO_SLOTS]>,
    dirty: AtomicBool,
}

impl CannonAmmoInventory {
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(std::array::from_fn(|_| ItemStack::EMPTY.clone())),
            dirty: AtomicBool::new(false),
        }
    }

    /// Inserts as much of `stack` as fits if it is valid ammo, returning the
    /// leftover stack.
    pub fn insert_ammo(&self, stack: &ItemStack) -> ItemStack {
        if stack.is_empty() || !potato_cannon::is_ammo(stack.item) {
            return stack.clone();
        }
        let mut remaining = stack.clone();
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let max = remaining.get_max_stack_size();
        // Merge into matching stacks first.
        for slot in slots.iter_mut() {
            if remaining.is_empty() {
                break;
            }
            if !slot.is_empty() && slot.are_equal(&remaining) && slot.item_count < max {
                let add = (max - slot.item_count).min(remaining.item_count);
                slot.increment(add);
                remaining.decrement(add);
                self.dirty.store(true, Ordering::Relaxed);
            }
        }
        // Then fill empty slots.
        for slot in slots.iter_mut() {
            if remaining.is_empty() {
                break;
            }
            if slot.is_empty() {
                let add = remaining.item_count.min(max);
                *slot = remaining.copy_with_count(add);
                remaining.decrement(add);
                self.dirty.store(true, Ordering::Relaxed);
            }
        }
        remaining
    }

    /// Consumes 1 valid ammo item from the first non-empty slot.
    pub fn take_one_ammo(&self) -> Option<(&'static pumpkin_data::item::Item, PotatoAmmo)> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in slots.iter_mut() {
            if !slot.is_empty()
                && let Some(ammo) = potato_cannon::ammo_for_item(slot.item)
            {
                let item = slot.item;
                slot.decrement(1);
                self.dirty.store(true, Ordering::Relaxed);
                return Some((item, ammo));
            }
        }
        None
    }

    /// Extracts the first non-empty stack (for sneak-click retrieval).
    pub fn take_first_stack(&self) -> ItemStack {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in slots.iter_mut() {
            if !slot.is_empty() {
                self.dirty.store(true, Ordering::Relaxed);
                return std::mem::replace(slot, ItemStack::EMPTY.clone());
            }
        }
        ItemStack::EMPTY.clone()
    }

    /// Comparator level `0..=15` proportional to slot fullness.
    #[must_use]
    pub fn comparator_output(&self) -> u8 {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut fill = 0.0f32;
        let mut non_empty = false;
        for slot in slots.iter() {
            if !slot.is_empty() {
                non_empty = true;
                fill += f32::from(slot.item_count) / f32::from(slot.get_max_stack_size().max(1));
            }
        }
        if !non_empty {
            return 0;
        }
        let ratio = fill / AMMO_SLOTS as f32;
        (ratio * 14.0).floor() as u8 + 1
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut inv = NbtCompound::new();
        inventory::write_stacks(slots.as_slice(), &mut inv);
        nbt.put_compound("Inventory", inv);
    }

    fn read_nbt(&self, nbt: &NbtCompound) {
        let Some(inv) = nbt.get_compound("Inventory") else {
            return;
        };
        let Some(read) = inventory::read_stacks(inv) else {
            return;
        };
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (dst, src) in slots.iter_mut().zip(read.into_iter()) {
            *dst = src;
        }
    }

    fn drain_all(&self) -> Vec<ItemStack> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        for slot in slots.iter_mut() {
            if !slot.is_empty() {
                out.push(std::mem::replace(slot, ItemStack::EMPTY.clone()));
            }
        }
        out
    }
}

impl Default for CannonAmmoInventory {
    fn default() -> Self {
        Self::new()
    }
}

impl Clearable for CannonAmmoInventory {
    fn clear(&self) {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in slots.iter_mut() {
            *slot = ItemStack::EMPTY.clone();
        }
        self.dirty.store(true, Ordering::Relaxed);
    }
}

impl Inventory for CannonAmmoInventory {
    fn size(&self) -> usize {
        AMMO_SLOTS
    }

    fn is_empty(&self) -> bool {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(ItemStack::is_empty)
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = slots.get_mut(slot) else {
            return ItemStack::EMPTY.clone();
        };
        if entry.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        self.dirty.store(true, Ordering::Relaxed);
        std::mem::replace(entry, ItemStack::EMPTY.clone())
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = slots.get_mut(slot) else {
            return ItemStack::EMPTY.clone();
        };
        if entry.is_empty() || amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let taken = entry.split(amount);
        self.dirty.store(true, Ordering::Relaxed);
        taken
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = slots.get_mut(slot) {
            *entry = stack;
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    fn is_valid_slot_for(&self, _slot: usize, stack: &ItemStack) -> bool {
        stack.is_empty() || potato_cannon::is_ammo(stack.item)
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Block entity for `aeronautics:mounted_potato_cannon`.
pub struct MountedPotatoCannonBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    ammo: Arc<CannonAmmoInventory>,
    cooldown: AtomicI32,
    dirty: AtomicBool,
}

impl MountedPotatoCannonBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: KineticCell::new(KineticData::default()),
            ammo: Arc::new(CannonAmmoInventory::new()),
            cooldown: AtomicI32::new(0),
            dirty: AtomicBool::new(false),
        }
    }

    fn speed(&self) -> f32 {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .speed
    }

    /// Fires one shot along the block's facing if ammo is available and the
    /// barrel is not blocked or cooling down.
    pub fn try_fire(&self, world: &Arc<World>) -> bool {
        if self.cooldown.load(Ordering::Relaxed) > 0 {
            return false;
        }
        let state = world.get_block_state_id(&self.position);
        if flag(state, "blocked") {
            return false;
        }
        let Some(facing) = directional_axis::facing(state) else {
            return false;
        };
        let Some((ammo_item, ammo)) = self.ammo.take_one_ammo() else {
            world.play_sound_fine(
                Sound::BlockDispenserFail,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.75,
                1.2,
            );
            self.cooldown.store(10, Ordering::Relaxed);
            return false;
        };

        let offset = facing.to_offset();
        let local_dir = Vector3::new(f64::from(offset.x), f64::from(offset.y), f64::from(offset.z));
        let local_muzzle = self.position.to_centered_f64() + local_dir * 0.85;

        let rpm = self.speed().abs();
        let speed_boost = 1.0 + f64::from((rpm / 256.0).min(1.0)) * 0.5;
        let launch_speed = BASE_LAUNCH_SPEED * f64::from(ammo.velocity_multiplier) * speed_boost;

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
                let recoil_mag = SUBLEVEL_RECOIL * ammo.knockback.max(0.5);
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

        let reload_scale = (1.0f32 - (rpm / 512.0).min(0.5)).max(0.5);
        let reload = ((ammo.reload_ticks as f32) * reload_scale).round() as i32;
        self.cooldown.store(reload.max(4), Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
        world.update_neighbors(&self.position, None);
        true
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
        if let Some(cd) = nbt.get_int("Cooldown") {
            entity.cooldown.store(cd.max(0), Ordering::Relaxed);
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
        self.ammo.write_nbt(nbt);
        nbt.put_int("Cooldown", self.cooldown.load(Ordering::Relaxed));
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
        let cd = self.cooldown.load(Ordering::Relaxed);
        if cd > 0 {
            self.cooldown.store((cd - 1).max(0), Ordering::Relaxed);
        }
        let state = world.get_block_state_id(&self.position);
        if flag(state, "powered") && !flag(state, "blocked") && self.cooldown.load(Ordering::Relaxed) == 0 {
            self.try_fire(world);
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
        self.write_nbt(&mut nbt);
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
                player_ent.get_horizontal_facing().opposite().to_block_direction()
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
        let was_powered = flag(state, "powered");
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
        if !was_powered
            && powered
            && !blocked
            && let Some(cannon) = cannon_at(args.world, args.position)
        {
            cannon.try_fire(args.world);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let Some(cannon) = cannon_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };

        if !args.item_stack.is_empty() && potato_cannon::is_ammo(args.item_stack.item) {
            let leftover = cannon.ammo.insert_ammo(args.item_stack);
            if leftover.item_count != args.item_stack.item_count {
                if args.player.gamemode.load() != GameMode::Creative {
                    *args.item_stack = leftover;
                }
                args.world.play_sound_fine(
                    Sound::EntityItemPickup,
                    SoundCategory::Blocks,
                    &args.position.to_centered_f64(),
                    0.5,
                    1.2,
                );
                args.world.update_neighbors(args.position, None);
                return BlockActionResult::Success;
            }
        }

        if args.item_stack.is_empty() && args.player.get_entity().is_sneaking() {
            let taken = cannon.ammo.take_first_stack();
            if !taken.is_empty() {
                let mut stack = taken;
                args.player.inventory.insert_stack_anywhere(&mut stack);
                if !stack.is_empty() {
                    args.world.drop_stack(args.position, stack);
                }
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
            for stack in cannon.ammo.drain_all() {
                args.world.drop_stack(args.position, stack);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::item::Item;

    #[test]
    fn cannon_ammo_inventory_accepts_only_potato_ammo_and_round_trips_nbt() {
        let inv = CannonAmmoInventory::new();
        let stone = ItemStack::new(4, &Item::COBBLESTONE);
        assert_eq!(inv.insert_ammo(&stone).item_count, 4);
        assert!(inv.is_empty());
        assert_eq!(inv.comparator_output(), 0);

        let potatoes = ItemStack::new(16, &Item::POTATO);
        assert!(inv.insert_ammo(&potatoes).is_empty());
        assert!(!inv.is_empty());
        assert!(inv.comparator_output() > 0);

        let mut nbt = NbtCompound::new();
        inv.write_nbt(&mut nbt);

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
