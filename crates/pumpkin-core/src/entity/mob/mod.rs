use super::{Entity, EntityBase, ai::pathfinder::Navigator, living::LivingEntity};
use crate::block::blocks::bubble_column::SURFACE_UPWARD_ACCELERATION;
use crate::entity::ai::behavior::temperament::Temperament;
use crate::entity::ai::brain::Brain;
use crate::entity::ai::brain::memory::PackedMemories;
use crate::entity::ai::control::body_rotation_control::BodyRotationControl;
use crate::entity::ai::control::jump_control::JumpControl;
use crate::entity::ai::control::look_control::LookControl;
use crate::entity::ai::control::move_control::MoveControl;
use crate::entity::ai::control::{LookControlTrait, MoveControlTrait};
use crate::entity::ai::goal::{Controls, GoalReach, goal_selector::GoalSelector};
use crate::entity::ai::sensing::Sensing;
use crate::entity::player::Player;
use crate::entity::predicate::EntityPredicate;
use crate::entity::projectile::arrow::ArrowEntity;
use crate::entity::vehicle::boat::BoatEntity;
use crate::plugin::api::events::entity::entity_target::{EntityTargetEvent, TargetReason};
use crate::server::Server;
use crate::world::World;
use crate::world::brightness::DAYLIGHT_BRIGHTNESS;
use crate::world::entity_islands::{self, AuditedReach};
use crate::world::natural_spawner::is_valid_spawn_floor;
use crossbeam::atomic::AtomicCell;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_data::{Block, BlockId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::Difficulty;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::wrap_degrees;
use pumpkin_util::random::xoroshiro128::Xoroshiro;
use pumpkin_util::random::{RandomGenerator, get_seed};
use pumpkin_util::version::JavaMinecraftVersion;
use rand::RngExt;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use uuid::Uuid;

pub mod bat;
pub mod blaze;
pub mod breeze;
pub mod cave_spider;
pub mod conversion;
pub mod creeper;
pub mod crossbow_attack_mob;
pub mod elder_guardian;
pub mod enderman;
pub mod endermite;
pub mod equipment;
pub mod evoker;
pub mod ghast;
pub mod giant;
pub mod guardian;
pub mod hoglin;
pub mod illusioner;
pub mod magma_cube;
pub mod neutral;
pub mod patrol;
pub mod phantom;
pub mod piglin;
pub mod piglin_ai;
pub mod piglin_brute;
pub mod pillager;
pub mod raider;
pub mod ravager;
pub mod shulker;
pub mod silverfish;
pub mod skeleton;
pub mod slime;
pub mod spawn;
pub mod spider;
pub mod sun_burn;
pub mod vex;
pub mod vindicator;
pub mod warden;
pub mod warden_spawn_tracker;
pub mod witch;
pub mod zoglin;
pub mod zombie;
pub mod zombified_piglin;

/// Vanilla `MobCategory.getNoDespawnDistance`, squared.
const NO_DESPAWN_DISTANCE_SQ: f64 = 32.0 * 32.0;

/// Vanilla `Monster.getWalkTargetValue`: darker spots score higher.
pub fn monster_walk_target_value<M: Mob + ?Sized>(mob: &M, pos: &BlockPos) -> f32 {
    -mob.get_entity()
        .world
        .load()
        .get_pathfinding_cost_from_light_levels(pos)
}

/// Vanilla `AbstractSkeleton.rideTick` and `Drowned.rideTick`: face the way the steered mob faces.
pub fn copy_steered_vehicle_body_yaw<M: Mob + ?Sized>(mob: &M) {
    if let Some(vehicle) = mob.get_mob_entity().steered().vehicle() {
        let body_yaw = vehicle.get_entity().body_yaw.load();
        mob.get_entity().body_yaw.store(body_yaw);
    }
}

/// The mob whose navigation and movement control a mob drives: its own, or the mob it steers.
pub struct SteeredMob<'a> {
    rider: &'a MobEntity,
    vehicle: Option<Arc<dyn EntityBase>>,
}

impl SteeredMob<'_> {
    /// Vanilla `getControlledVehicle` when it is a mob this one steers.
    #[must_use]
    pub fn vehicle(&self) -> Option<&dyn EntityBase> {
        self.vehicle.as_deref()
    }

    #[must_use]
    pub fn mob_entity(&self) -> &MobEntity {
        self.vehicle
            .as_deref()
            .and_then(EntityBase::get_mob)
            .map_or(self.rider, |mob| mob.get_mob_entity())
    }

    pub fn navigator(&self) -> std::sync::MutexGuard<'_, Navigator> {
        self.mob_entity()
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn move_control(&self) -> std::sync::MutexGuard<'_, Box<dyn MoveControlTrait>> {
        self.mob_entity()
            .move_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
pub struct MobEntity {
    pub living_entity: LivingEntity,
    pub goals_selector: GoalSelector,
    pub target_selector: GoalSelector,
    /// Move and look controls lock this while held, so never lock a control while holding it.
    pub navigator: std::sync::Mutex<Navigator>,
    pending_navigation_updates: crossbeam::queue::SegQueue<(BlockPos, Uuid, u64)>,
    pub target: std::sync::Mutex<Option<Weak<dyn EntityBase>>>,
    pub look_control: std::sync::Mutex<Box<dyn LookControlTrait>>,
    pub sensing: std::sync::Mutex<Sensing>,
    pub move_control: std::sync::Mutex<Box<dyn MoveControlTrait>>,
    pub jump_control: std::sync::Mutex<JumpControl>,
    pub body_rotation_control: std::sync::Mutex<BodyRotationControl>,
    brain: std::sync::Mutex<Option<Brain>>,
    brain_memory_clear_requested: AtomicBool,
    brain_refresh_requested: AtomicBool,
    removal_cleanup_done: AtomicBool,
    pub position_target: AtomicCell<BlockPos>,
    pub position_target_range: AtomicI32,
    pub love_ticks: AtomicI32,
    pub breeding_cooldown: AtomicI32,
    pub breeder: AtomicCell<Option<Uuid>>,
    pub persistence_required: AtomicBool,
    pub ambient_sound_time: AtomicI32,
    pending_riders: std::sync::Mutex<Vec<Arc<dyn EntityBase>>>,
    pending_vehicle: std::sync::Mutex<Option<Arc<dyn EntityBase>>>,
    mob_flags: AtomicU8,
}
impl MobEntity {
    /// Vanilla `Mob.getNavigation`/`getMoveControl`: a rider steering a mob drives that mob.
    /// Only the mob's own AI step ticks its own navigator and move control directly.
    pub fn steered(&self) -> SteeredMob<'_> {
        let entity = &self.living_entity.entity;
        let vehicle = entity.get_vehicle().filter(|vehicle| {
            vehicle.get_mob().is_some()
                && vehicle
                    .get_controlling_passenger()
                    .is_some_and(|rider| rider.get_entity().entity_id == entity.entity_id)
        });
        SteeredMob {
            rider: self,
            vehicle,
        }
    }

    /// Vanilla `Mob.onAttributeUpdated`: follow range changes resize the path search.
    pub(crate) fn on_attribute_updated(&self, attribute: u8) {
        if attribute == Attributes::GENERIC_FOLLOW_RANGE.id {
            self.steered()
                .navigator()
                .update_pathfinder_max_visited_nodes();
        }
    }

    pub fn set_speed(&self, speed: f32) {
        self.living_entity.set_speed(speed);
        let input = self.living_entity.movement_input.load();
        self.living_entity
            .movement_input
            .store(Vector3::new(input.x, input.y, f64::from(speed)));
    }

    /// Vanilla `Mob.stopInPlace`.
    pub fn stop_in_place(&self) {
        self.steered().navigator().stop();
        // Sideways and upward input; `set_speed` clears the forward input.
        self.living_entity.movement_input.store(Vector3::default());
        self.set_speed(0.0);
        self.living_entity.entity.velocity.store(Vector3::default());
        self.living_entity.entity.reset_angular_leash_momentum();
    }

    const CONTROL_FLAGS_UPDATE_INTERVAL: i32 = 5;
    const AI_DISABLED_FLAG: u8 = 1;
    const LEFT_HANDED_FLAG: u8 = 2;
    const ATTACKING_FLAG: u8 = 4;
    const CAN_PICK_UP_LOOT_FLAG: u8 = 8;

    pub const MAX_WEARING_ARMOR_CHANCE: f32 = 0.15;
    pub const DEFAULT_AMBIENT_SOUND_INTERVAL: i32 = 80;
    pub const WEARING_ARMOR_UPGRADE_MATERIAL_CHANCE: f32 = 0.1087;
    pub const WEARING_ARMOR_UPGRADE_MATERIAL_ATTEMPTS: f32 = 3.0;
    pub const MAX_PICKUP_LOOT_CHANCE: f32 = 0.55;
    pub const MAX_ENCHANTED_ARMOR_CHANCE: f32 = 0.5;
    pub const MAX_ENCHANTED_WEAPON_CHANCE: f32 = 0.25;
    pub const GUARANTEED_DROP_CHANCE: f32 = 2.0;
    pub const EQUIPMENT_POPULATION_ORDER: [EquipmentSlot; 4] = [
        EquipmentSlot::HEAD,
        EquipmentSlot::CHEST,
        EquipmentSlot::LEGS,
        EquipmentSlot::FEET,
    ];

    #[must_use]
    pub const fn get_equipment_for_slot(
        slot: &EquipmentSlot,
        armor_type: i32,
    ) -> Option<&'static Item> {
        match slot {
            EquipmentSlot::Head(_) => match armor_type {
                0 => Some(&Item::LEATHER_HELMET),
                1 => Some(&Item::GOLDEN_HELMET),
                2 => Some(&Item::CHAINMAIL_HELMET),
                3 => Some(&Item::IRON_HELMET),
                4 => Some(&Item::DIAMOND_HELMET),
                _ => None,
            },
            EquipmentSlot::Chest(_) => match armor_type {
                0 => Some(&Item::LEATHER_CHESTPLATE),
                1 => Some(&Item::GOLDEN_CHESTPLATE),
                2 => Some(&Item::CHAINMAIL_CHESTPLATE),
                3 => Some(&Item::IRON_CHESTPLATE),
                4 => Some(&Item::DIAMOND_CHESTPLATE),
                _ => None,
            },
            EquipmentSlot::Legs(_) => match armor_type {
                0 => Some(&Item::LEATHER_LEGGINGS),
                1 => Some(&Item::GOLDEN_LEGGINGS),
                2 => Some(&Item::CHAINMAIL_LEGGINGS),
                3 => Some(&Item::IRON_LEGGINGS),
                4 => Some(&Item::DIAMOND_LEGGINGS),
                _ => None,
            },
            EquipmentSlot::Feet(_) => match armor_type {
                0 => Some(&Item::LEATHER_BOOTS),
                1 => Some(&Item::GOLDEN_BOOTS),
                2 => Some(&Item::CHAINMAIL_BOOTS),
                3 => Some(&Item::IRON_BOOTS),
                4 => Some(&Item::DIAMOND_BOOTS),
                _ => None,
            },
            _ => None,
        }
    }

    #[must_use]
    pub fn new(entity: Entity) -> Self {
        Self {
            living_entity: LivingEntity::new(entity),
            goals_selector: GoalSelector::default(),
            target_selector: GoalSelector::default(),
            navigator: std::sync::Mutex::new(Navigator::default()),
            pending_navigation_updates: crossbeam::queue::SegQueue::new(),
            target: std::sync::Mutex::new(None),
            look_control: std::sync::Mutex::new(Box::new(LookControl::default())),
            sensing: std::sync::Mutex::new(Sensing::default()),
            move_control: std::sync::Mutex::new(Box::new(MoveControl::default())),
            jump_control: std::sync::Mutex::new(JumpControl::default()),
            body_rotation_control: std::sync::Mutex::new(BodyRotationControl::default()),
            brain: std::sync::Mutex::new(None),
            brain_memory_clear_requested: AtomicBool::new(false),
            brain_refresh_requested: AtomicBool::new(false),
            removal_cleanup_done: AtomicBool::new(false),
            position_target: AtomicCell::new(BlockPos::ZERO),
            position_target_range: AtomicI32::new(-1),
            love_ticks: AtomicI32::new(0),
            breeding_cooldown: AtomicI32::new(0),
            breeder: AtomicCell::new(None),
            persistence_required: AtomicBool::new(false),
            ambient_sound_time: AtomicI32::new(0),
            pending_riders: std::sync::Mutex::new(Vec::new()),
            pending_vehicle: std::sync::Mutex::new(None),
            mob_flags: AtomicU8::new(0),
        }
    }

    pub fn has_position_target(&self) -> bool {
        self.position_target_range.load(Relaxed) != -1
    }

    pub fn is_in_position_target_range(&self) -> bool {
        self.is_in_position_target_range_pos(&self.living_entity.entity.block_pos.load())
    }

    pub fn is_in_position_target_range_pos(&self, block_pos: &BlockPos) -> bool {
        let position_target_range = self.position_target_range.load(Relaxed);
        if position_target_range == -1 {
            true
        } else {
            self.position_target.load().squared_distance(block_pos)
                < position_target_range * position_target_range
        }
    }

    pub fn set_attacking(&self, attacking: bool) {
        self.set_mob_flag(Self::ATTACKING_FLAG, attacking);
    }

    pub fn is_attacking(&self) -> bool {
        (self.mob_flags.load(Relaxed) & Self::ATTACKING_FLAG) != 0
    }

    pub fn set_left_handed(&self, left_handed: bool) {
        self.set_mob_flag(Self::LEFT_HANDED_FLAG, left_handed);
    }

    pub fn can_pick_up_loot(&self) -> bool {
        (self.mob_flags.load(Relaxed) & Self::CAN_PICK_UP_LOOT_FLAG) != 0
    }

    pub fn set_can_pick_up_loot(&self, value: bool) {
        self.set_mob_flag(Self::CAN_PICK_UP_LOOT_FLAG, value);
    }

    pub fn is_left_handed(&self) -> bool {
        (self.mob_flags.load(Relaxed) & Self::LEFT_HANDED_FLAG) != 0
    }

    pub fn set_no_ai(&self, no_ai: bool) {
        self.set_mob_flag(Self::AI_DISABLED_FLAG, no_ai);
    }

    pub fn is_no_ai(&self) -> bool {
        (self.mob_flags.load(Relaxed) & Self::AI_DISABLED_FLAG) != 0
    }

    pub(crate) fn on_navigation_block_changed(
        &self,
        position: BlockPos,
        world: Uuid,
        sequence: u64,
    ) {
        if let Ok(mut navigator) = self.navigator.try_lock() {
            if !self.pending_navigation_updates.is_empty() {
                self.apply_navigation_updates(&mut navigator);
            }
            Self::apply_single_navigation_update(
                &self.living_entity,
                &mut navigator,
                position,
                world,
                sequence,
            );
            return;
        }
        self.pending_navigation_updates
            .push((position, world, sequence));
        self.process_navigation_updates();
    }

    pub(crate) fn process_navigation_updates(&self) {
        if self.pending_navigation_updates.is_empty() {
            return;
        }
        let mut navigator = match self.navigator.try_lock() {
            Ok(navigator) => navigator,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        self.apply_navigation_updates(&mut navigator);
    }

    fn apply_single_navigation_update(
        living_entity: &LivingEntity,
        navigator: &mut Navigator,
        position: BlockPos,
        world: Uuid,
        sequence: u64,
    ) {
        if living_entity.entity.world.load().uuid == world
            && navigator.get_path().is_some_and(|path| {
                path.world_change
                    .is_none_or(|(path_world, seen)| path_world == world && seen < sequence)
            })
            && navigator.should_recompute_path(living_entity, position)
        {
            navigator.recompute_path(living_entity);
        }
    }

    fn apply_navigation_updates(&self, navigator: &mut Navigator) {
        // A search can enqueue more changes; leave those for the next owner boundary.
        for _ in 0..self.pending_navigation_updates.len() {
            let Some((position, world, sequence)) = self.pending_navigation_updates.pop() else {
                break;
            };
            Self::apply_single_navigation_update(
                &self.living_entity,
                navigator,
                position,
                world,
                sequence,
            );
        }
    }

    /// Vanilla `Mob.serverAiStep`: sensing, goals, navigation and controls.
    pub fn server_ai_step(&self, mob: &dyn Mob, caller: &dyn EntityBase) {
        self.living_entity.no_action_time.fetch_add(1, Relaxed);
        let tick_count = self.living_entity.entity.tick_count.load(Relaxed);
        let entity_id = self.living_entity.entity.entity_id;

        self.process_navigation_updates();

        self.sensing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tick();

        if (tick_count + entity_id) % 2 != 0 && tick_count > 1 {
            GoalSelector::tick_goals(&self.target_selector, mob, false);
            GoalSelector::tick_goals(&self.goals_selector, mob, false);
        } else {
            GoalSelector::tick(&self.target_selector, mob);
            GoalSelector::tick(&self.goals_selector, mob);
        }

        let navigation_target = {
            let mut navigator = self
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.apply_navigation_updates(&mut navigator);
            if mob.ticks_navigation() {
                navigator.tick(&self.living_entity)
            } else {
                None
            }
        };

        // Vanilla PathNavigation.tick hands its waypoint to `mob.getMoveControl()`.
        if let Some(target) = navigation_target {
            self.steered().move_control().set_wanted_position(
                target.position.x,
                target.position.y,
                target.position.z,
                target.speed_modifier,
            );
        }

        // Vanilla `Animal.customServerAiStep`: love mode only lasts while adult and off cooldown.
        if mob.as_animal().is_some() && mob.as_ageable().is_some_and(|a| a.get_age() != 0) {
            self.reset_love_ticks();
        }
        mob.custom_server_ai_step(caller);

        {
            let mut move_control = self
                .move_control
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            move_control.tick(mob);
        };

        if mob.ticks_look_control() {
            let mut look_control = self
                .look_control
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            look_control.tick(mob);
        }

        self.jump_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tick(mob);
    }

    pub fn clear_ai_goals(&self, mob: &dyn Mob) {
        self.goals_selector.clear(mob);
        self.target_selector.clear(mob);
    }

    #[must_use]
    pub fn drop_chance(&self, slot: &EquipmentSlot) -> f32 {
        self.living_entity
            .equipment_drop_chances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .copied()
            .unwrap_or(crate::entity::mob::equipment::DEFAULT_EQUIPMENT_DROP_CHANCE)
    }

    pub fn set_persistence_required(&self) {
        self.persistence_required.store(true, Relaxed);
    }

    pub fn look_at(&self, target: &Entity, max_yaw: f32, max_pitch: f32) {
        let entity = &self.living_entity.entity;
        let pos = entity.pos.load();
        let target_pos = target.pos.load();
        let dx = target_pos.x - pos.x;
        let dz = target_pos.z - pos.z;
        let dy = target.get_eye_y() - entity.get_eye_y();
        let yaw = (dz.atan2(dx).to_degrees() as f32) - 90.0;
        let pitch = -(dy.atan2(dx.hypot(dz)).to_degrees() as f32);
        let rotlerp = |from: f32, to: f32, max: f32| {
            from + pumpkin_util::math::wrap_degrees(to - from).clamp(-max, max)
        };
        entity
            .pitch
            .store(rotlerp(entity.pitch.load(), pitch, max_pitch));
        entity.yaw.store(rotlerp(entity.yaw.load(), yaw, max_yaw));
    }

    pub fn set_drop_chance(&self, slot: &EquipmentSlot, chance: f32) {
        self.living_entity
            .equipment_drop_chances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(slot.clone(), chance);
    }

    pub fn set_guaranteed_drop(&self, slot: &EquipmentSlot) {
        self.set_drop_chance(slot, Self::GUARANTEED_DROP_CHANCE);
    }

    /// Equips `stack` and tells tracking clients, returning what was in the slot.
    #[must_use]
    pub fn first_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        self.living_entity
            .entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .cloned()
    }

    #[must_use]
    pub fn is_slot_empty(&self, slot: &EquipmentSlot) -> bool {
        self.living_entity
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .is_empty()
    }

    pub fn set_item_slot(&self, slot: &EquipmentSlot, stack: ItemStack) -> ItemStack {
        let previous = self
            .living_entity
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .put(slot, stack.clone());
        self.living_entity
            .send_equipment_changes(&[(slot.clone(), stack)]);
        previous
    }

    pub fn set_item_slot_and_drop_when_killed(&self, slot: &EquipmentSlot, stack: ItemStack) {
        self.set_item_slot(slot, stack);
        self.set_guaranteed_drop(slot);
    }

    pub fn read_legacy_saddle(&self, saddled: bool) {
        if saddled && self.is_slot_empty(&EquipmentSlot::SADDLE) {
            self.set_item_slot_and_drop_when_killed(
                &EquipmentSlot::SADDLE,
                ItemStack::new(1, &Item::SADDLE),
            );
        }
    }

    fn write_drop_chances(&self, nbt: &mut NbtCompound) {
        let chances = self
            .living_entity
            .equipment_drop_chances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut compound = NbtCompound::new();
        for (slot, chance) in chances.iter() {
            if *chance != crate::entity::mob::equipment::DEFAULT_EQUIPMENT_DROP_CHANCE {
                compound.put_float(slot.to_name(), *chance);
            }
        }
        if !compound.child_tags.is_empty() {
            nbt.put("drop_chances", pumpkin_nbt::tag::NbtTag::Compound(compound));
        }
    }

    fn read_drop_chances(&self, nbt: &NbtCompound) {
        let Some(compound) = nbt.get_compound("drop_chances") else {
            return;
        };
        let mut chances = self
            .living_entity
            .equipment_drop_chances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (name, tag) in &compound.child_tags {
            if let Some(slot) = EquipmentSlot::get_from_name(name)
                && let Some(chance) = tag.extract_float()
            {
                chances.insert(slot.clone(), chance);
            }
        }
    }

    pub(crate) fn finish_removal(&self, mob: &dyn Mob) {
        if !self.removal_cleanup_done.swap(true, Ordering::AcqRel) {
            self.clear_brain_memories();
            mob.on_removed();
        }
    }

    pub(crate) fn clear_brain_memories(&self) {
        self.brain_memory_clear_requested
            .store(true, Ordering::Release);
        self.process_brain_memory_clear();
    }

    fn process_brain_memory_clear(&self) {
        while self.brain_memory_clear_requested.load(Ordering::Acquire) {
            let mut brain = match self.brain.try_lock() {
                Ok(brain) => brain,
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return,
            };
            let Some(brain) = brain.as_mut() else {
                return;
            };
            if self.take_brain_memory_clear_request() {
                brain.clear_memories();
            }
        }
    }

    pub(crate) fn take_brain_memory_clear_request(&self) -> bool {
        self.brain_memory_clear_requested.load(Ordering::Acquire)
            && self
                .brain_memory_clear_requested
                .swap(false, Ordering::AcqRel)
    }

    /// Accesses the species' brain, building it on first use.
    /// Neither `make_brain` nor the callback may lock this brain again; Brain callbacks use `BrainTick`.
    /// Reads another mob's brain without building one. A brain busy in its own tick reads as
    /// empty, so a mob checks itself through its `BrainTick` instead.
    pub fn brain_has_memory_value(
        &self,
        id: crate::entity::ai::brain::memory::MemoryModuleId,
    ) -> bool {
        self.brain
            .try_lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|brain| brain.has_memory_value(id)))
            .unwrap_or(false)
    }

    pub fn with_brain<R>(&self, mob: &dyn Mob, callback: impl FnOnce(&mut Brain) -> R) -> R {
        let result = {
            let mut slot = self
                .brain
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let brain = slot.get_or_insert_with(|| mob.make_brain(&PackedMemories::empty()));
            if self.take_brain_memory_clear_request() {
                brain.clear_memories();
            }
            callback(brain)
        };
        self.process_brain_memory_clear();
        result
    }

    /// Installs an already built brain, such as one restored from saved memories.
    pub fn set_brain(&self, brain: Brain) {
        *self
            .brain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(brain);
        self.process_brain_memory_clear();
    }

    /// Vanilla `refreshBrain`: stops running behaviors, then rebuilds the brain from its memories.
    pub fn refresh_brain(&self, mob: &dyn Mob) {
        let world = self.living_entity.entity.world.load_full();
        let time = world.get_world_age();
        self.with_brain(mob, |brain| {
            brain.stop_all(&world, mob, time);
            let packed = brain.pack();
            *brain = mob.make_brain(&packed);
        });
    }

    pub fn request_refresh_brain(&self) {
        self.brain_refresh_requested.store(true, Ordering::Release);
    }

    pub fn tick_brain(&self, mob: &dyn Mob) {
        let world = self.living_entity.entity.world.load_full();
        let time = world.get_world_age();
        let mut pending = self.with_brain(mob, |brain| {
            brain.tick(&world, mob, time);
            brain.take_effects()
        });
        while !pending.is_empty() {
            let mut next = Vec::new();
            for effect in pending {
                if let Some(update) = effect(mob) {
                    let more = self.with_brain(mob, |brain| {
                        brain.apply_deferred_update(&world, mob, time, update)
                    });
                    next.extend(more);
                }
            }
            pending = next;
        }
        if self.brain_refresh_requested.swap(false, Ordering::AcqRel) {
            self.refresh_brain(mob);
        }
    }

    pub fn write_mob_nbt(&self, mob: &dyn Mob, nbt: &mut NbtCompound) {
        self.write_drop_chances(nbt);
        nbt.put_compound(
            "Brain",
            self.with_brain(mob, |brain| brain.pack().into_nbt()),
        );
        if self.is_no_ai() {
            nbt.put_bool("NoAI", true);
        }
        if self.is_left_handed() {
            nbt.put_bool("LeftHanded", true);
        }
        if self.can_pick_up_loot() {
            nbt.put_bool("CanPickUpLoot", true);
        }
        if self.persistence_required.load(Relaxed) {
            nbt.put_bool("PersistenceRequired", true);
        }
    }

    pub fn read_mob_nbt(&self, nbt: &NbtCompound) {
        self.read_drop_chances(nbt);
        // Vanilla getBooleanOr: `/data remove ... NoAI` turns the AI back on.
        self.set_no_ai(nbt.get_bool("NoAI").unwrap_or(false));
        if let Some(left_handed) = nbt.get_bool("LeftHanded") {
            self.set_left_handed(left_handed);
        }
        if let Some(can_pick_up_loot) = nbt.get_bool("CanPickUpLoot") {
            self.set_can_pick_up_loot(can_pick_up_loot);
        }
        if let Some(persistence_required) = nbt.get_bool("PersistenceRequired") {
            self.persistence_required
                .store(persistence_required, Relaxed);
        }
    }

    pub fn add_goal<G: crate::entity::ai::goal::Goal + 'static>(&self, priority: u8, goal: G) {
        self.goals_selector.add_goal(priority, Box::new(goal));
    }

    pub fn add_target_goal<G: crate::entity::ai::goal::Goal + 'static>(
        &self,
        priority: u8,
        goal: G,
    ) {
        self.target_selector.add_goal(priority, Box::new(goal));
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches Mob::apply_mob_target and Wasm host callers"
    )]
    pub fn set_target(&self, target: Option<Arc<dyn EntityBase>>) {
        let mut t = self
            .target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *t = target.as_ref().map(Arc::downgrade);
    }

    /// The target, checked again on every read so a player who turns creative is dropped.
    pub fn get_target(&self) -> Option<Arc<dyn EntityBase>> {
        let target = self
            .target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)?;
        (EntityPredicate::ExceptCreativeOrSpectator.test(target.get_entity())
            && self.living_entity.can_attack(target.as_ref()))
        .then_some(target)
    }

    fn set_mob_flag(&self, flag: u8, value: bool) {
        let old_b = self.mob_flags.load(Ordering::Relaxed);

        let new_b = if value { old_b | flag } else { old_b & !flag };

        if new_b != old_b {
            self.mob_flags.store(new_b, Ordering::Relaxed);

            self.living_entity
                .entity
                .set_synced_data(tracked_data::mob_entity::DATA_MOB_FLAGS_ID, new_b);
        }
    }

    pub fn is_in_love(&self) -> bool {
        self.love_ticks.load(Relaxed) > 0
    }

    pub fn set_love_ticks(&self, ticks: i32, breeder: Option<Uuid>) {
        self.love_ticks.store(ticks, Relaxed);
        self.breeder.store(breeder);
    }

    pub fn reset_love_ticks(&self) {
        self.love_ticks.store(0, Relaxed);
    }

    pub fn is_breeding_ready(&self) -> bool {
        self.living_entity.entity.age.load(Relaxed) == 0
            && self.breeding_cooldown.load(Relaxed) <= 0
    }

    pub fn is_in_attack_range(&self, target: &dyn EntityBase) -> bool {
        const DEFAULT_ATTACK_RANGE: f64 = 0.828_427_12; // sqrt(2.04) - 0.6

        // TODO: Implement DataComponent lookup for ATTACK_RANGE when components are ready
        let max_range = DEFAULT_ATTACK_RANGE;
        let min_range = 0.0;

        let target_hitbox = target.get_entity().bounding_box.load();

        if !self.get_attack_box(max_range).intersects(&target_hitbox) {
            return false;
        }

        min_range <= 0.0 || !self.get_attack_box(min_range).intersects(&target_hitbox)
    }

    pub fn is_dark_enough_to_spawn(world: &World, pos: &BlockPos, is_thundering: bool) -> bool {
        let sky_light = world.get_sky_light_level(pos);
        if sky_light > rand::random_range(0..32) {
            return false;
        }

        let dimension = &world.dimension;
        let block_light_limit = dimension.monster_spawn_block_light_limit;

        let block_light = world.get_block_light_level(pos).unwrap_or(0);
        if block_light_limit < 15 && block_light > block_light_limit {
            return false;
        }

        let current_brightness = if is_thundering {
            (sky_light - 10).max(block_light)
        } else {
            sky_light.max(block_light)
        };

        // TODO
        let mut random = RandomGenerator::Xoroshiro(Xoroshiro::from_seed(get_seed()));
        current_brightness <= dimension.monster_spawn_light_level.get(&mut random) as u8
    }

    pub fn check_mob_spawn_rules(
        entity_type: &'static EntityType,
        world: &World,
        pos: &BlockPos,
    ) -> bool {
        is_valid_spawn_floor(world.get_block_state(&pos.down()), entity_type)
    }

    pub fn check_monster_spawn_rules(
        entity_type: &'static EntityType,
        world: &World,
        pos: &BlockPos,
        is_thundering: bool,
    ) -> bool {
        if world.level_info.load().difficulty == Difficulty::Peaceful {
            return false;
        }

        if !Self::is_dark_enough_to_spawn(world, pos, is_thundering) {
            return false;
        }

        Self::check_mob_spawn_rules(entity_type, world, pos)
    }

    pub fn check_any_light_monster_spawn_rules(
        entity_type: &'static EntityType,
        world: &World,
        pos: &BlockPos,
    ) -> bool {
        if world.level_info.load().difficulty == Difficulty::Peaceful {
            return false;
        }

        Self::check_mob_spawn_rules(entity_type, world, pos)
    }

    pub fn check_surface_monsters_spawn_rules(
        entity_type: &'static EntityType,
        world: &World,
        pos: &BlockPos,
        is_thundering: bool,
    ) -> bool {
        Self::check_monster_spawn_rules(entity_type, world, pos, is_thundering)
            && world.can_see_sky(pos)
    }

    pub fn check_animal_spawn_rules(world: &World, pos: &BlockPos) -> bool {
        let below = pos.down();
        world
            .get_block(&below)
            .has_tag(&tag::Block::MINECRAFT_ANIMALS_SPAWNABLE_ON)
            && Self::is_bright_enough_to_spawn(world, pos)
    }

    pub fn is_bright_enough_to_spawn(world: &World, pos: &BlockPos) -> bool {
        world.get_raw_brightness(pos, 0) > 8
    }

    pub fn check_surface_water_animal_spawn_rules(world: &World, pos: &BlockPos) -> bool {
        let sea_level = world.sea_level;
        let min_spawn_level = sea_level - 13;
        pos.0.y >= min_spawn_level
            && pos.0.y <= sea_level
            && world
                .get_fluid(&pos.down())
                .has_tag(&tag::Fluid::MINECRAFT_WATER)
            && world.get_block(&pos.up()) == &Block::WATER
    }

    pub fn check_surface_ageable_water_creature_spawn_rules(world: &World, pos: &BlockPos) -> bool {
        Self::check_surface_water_animal_spawn_rules(world, pos)
    }

    pub fn try_attack(&self, caller: &dyn EntityBase, target: &dyn EntityBase) -> bool {
        if self.living_entity.dead.load(Relaxed) {
            return false;
        }

        let attack_damage: f32 =
            self.living_entity
                .get_attribute_value(&Attributes::GENERIC_ATTACK_DAMAGE) as f32;

        let damaged = target.damage_with_context(
            target,
            attack_damage,
            DamageType::MOB_ATTACK,
            None,
            Some(caller),
            Some(caller),
        );

        if damaged {
            self.living_entity.set_last_hurt_mob(target);
        }
        damaged
    }

    fn get_attack_box(&self, attack_range: f64) -> BoundingBox {
        let vehicle_opt = self.living_entity.entity.get_vehicle();

        let base_box = vehicle_opt.as_ref().map_or_else(
            || self.living_entity.entity.bounding_box.load(),
            |vehicle| {
                let vehicle_box = vehicle.get_entity().bounding_box.load();
                let my_box = self.living_entity.entity.bounding_box.load();

                BoundingBox {
                    min: Vector3::new(
                        my_box.min.x.min(vehicle_box.min.x),
                        my_box.min.y,
                        my_box.min.z.min(vehicle_box.min.z),
                    ),
                    max: Vector3::new(
                        my_box.max.x.max(vehicle_box.max.x),
                        my_box.max.y,
                        my_box.max.z.max(vehicle_box.max.z),
                    ),
                }
            },
        );

        base_box.expand(attack_range, 0.0, attack_range)
    }

    /// Turns the body toward the target's eyes, at most `y_max` and `x_max` degrees per call.
    pub fn look_at_entity(&self, target: &dyn EntityBase, y_max: f32, x_max: f32) {
        let entity = &self.living_entity.entity;
        let pos = entity.pos.load();
        let target_entity = target.get_entity();
        let target_pos = target_entity.pos.load();
        let xd = target_pos.x - pos.x;
        let zd = target_pos.z - pos.z;
        let yd = if target.get_living_entity().is_some() {
            target_entity.get_eye_y() - entity.get_eye_y()
        } else {
            let bounding_box = target_entity.bounding_box.load();
            f64::midpoint(bounding_box.min.y, bounding_box.max.y) - entity.get_eye_y()
        };
        let sd = xd.hypot(zd);
        let y_rot = (zd.atan2(xd).to_degrees() as f32) - 90.0;
        let x_rot = -(yd.atan2(sd).to_degrees() as f32);
        let rotlerp =
            |from: f32, to: f32, max: f32| from + wrap_degrees(to - from).clamp(-max, max);
        entity
            .pitch
            .store(rotlerp(entity.pitch.load(), x_rot, x_max));
        entity.yaw.store(rotlerp(entity.yaw.load(), y_rot, y_max));
    }

    /// Brightness at the mob's eye (sky and block light) reaches daylight.
    pub fn is_in_daylight(&self) -> bool {
        let entity = &self.living_entity.entity;
        entity
            .world
            .load()
            .get_light_level_dependent_magic_value(&entity.get_eye_pos().to_block_pos())
            >= DAYLIGHT_BRIGHTNESS
    }

    pub fn mob_interact(
        &self,
        player: &Arc<Player>,
        item_stack: &mut ItemStack,
        can_be_leashed: bool,
    ) -> bool {
        let entity = &self.living_entity.entity;

        // If already leashed to player, right-clicking unleashes the mob
        let currently_leashed = entity.is_leashed();

        if currently_leashed {
            entity.unleash();
            let lead_item =
                pumpkin_data::item_stack::ItemStack::new(1, &pumpkin_data::item::Item::LEAD);
            entity
                .world
                .load()
                .drop_stack(&entity.block_pos.load(), lead_item);
            return true;
        }

        // If holding a lead, leash the mob to the player
        if (item_stack.item.registry_key == "lead"
            || item_stack.item.registry_key == "minecraft:lead")
            && can_be_leashed
        {
            let diff = entity.pos.load() - player.get_entity().pos.load();
            let dist_sq = diff.length_squared();
            if dist_sq <= Entity::LEASH_SNAP_DISTANCE * Entity::LEASH_SNAP_DISTANCE {
                entity.leash_to(player.clone() as Arc<dyn EntityBase>);
                if player.gamemode.load() != pumpkin_util::GameMode::Creative {
                    item_stack.decrement(1);
                }
                return true;
            }
        }

        false
    }

    /// `Mob.checkDespawn`. Nothing despawns while no player is in the world.
    pub fn check_despawn(&self, mob: &dyn Mob) {
        let entity = &self.living_entity.entity;
        let world = entity.world.load();

        if world.level_info.load().difficulty == Difficulty::Peaceful
            && mob.should_despawn_in_peaceful()
        {
            mob.get_entity().remove();
            return;
        }

        if self.persistence_required.load(Relaxed)
            || mob.requires_custom_persistence()
            || entity.get_vehicle().is_some()
            || (**entity.custom_name.load()).is_some()
        {
            self.living_entity.no_action_time.store(0, Relaxed);
            return;
        }

        let pos = entity.pos.load();
        let nearest_dist_sq = world
            .players
            .load()
            .iter()
            .filter(|p| p.gamemode.load() != pumpkin_util::GameMode::Spectator)
            .map(|p| p.get_entity().pos.load().squared_distance_to_vec(&pos))
            .min_by(f64::total_cmp);

        let Some(nearest_dist_sq) = nearest_dist_sq else {
            return;
        };

        // Mobs like a converting zombie villager refuse to despawn (`removeWhenFarAway`).
        let remove_when_far_away = mob.remove_when_far_away(nearest_dist_sq);
        let despawn_distance = f64::from(entity.entity_type.category.despawn_distance);
        if nearest_dist_sq > despawn_distance * despawn_distance && remove_when_far_away {
            mob.get_entity().remove();
        }

        if self.living_entity.no_action_time.load(Relaxed) > 600
            && rand::random::<i32>().wrapping_abs() % 800 == 0
            && nearest_dist_sq > NO_DESPAWN_DISTANCE_SQ
            && remove_when_far_away
        {
            mob.get_entity().remove();
        } else if nearest_dist_sq < NO_DESPAWN_DISTANCE_SQ {
            self.living_entity.no_action_time.store(0, Relaxed);
        }
    }
}

/// Least slippery block in the game data, which lets walking speed up the most.
static LEAST_SLIPPERINESS: LazyLock<f32> = LazyLock::new(|| {
    (0..BlockId::COUNT)
        .filter_map(BlockId::new)
        .map(|id| id.to_block().slipperiness)
        .fold(f32::MAX, f32::min)
});

impl MobEntity {
    /// What this mob can touch next tick, if its species and goals are audited.
    pub fn audited_reach(&self, mob: &dyn Mob) -> Option<AuditedReach> {
        let living = &self.living_entity;
        let entity = &living.entity;
        // Effects, enchanted boots and attachments can act outside the audited movement path.
        if !mob.has_audited_tick()
            || !living
                .active_effects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
            || !living
                .entity_equipment
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&EquipmentSlot::FEET)
                .is_empty()
            || entity.has_vehicle()
            || entity.has_passengers()
            || entity
                .leashed_to
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        {
            return None;
        }

        let mut goals = GoalReach::default();
        GoalSelector::tick_reach(&self.goals_selector, mob, &mut goals)?;
        GoalSelector::tick_reach(&self.target_selector, mob, &mut goals)?;

        let (route, path_length) = {
            let navigator = self
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let route = navigator
                .get_path()
                .filter(|path| !path.is_done())
                .and_then(|path| {
                    // A stopped goal can leave its faster route active.
                    goals.speed = goals.speed.max(navigator.get_speed_modifier());
                    // Area checked by `shouldRecomputePath`.
                    let end = path.get_end_node()?.pos.0.to_f64();
                    let middle = (end + entity.pos.load()) * 0.5;
                    let radius = (path.get_node_count() - path.get_next_node_index()) as f64 + 1.0;
                    Some(BoundingBox::new(middle, middle).expand(radius, radius, radius))
                });
            (route, f64::from(navigator.max_path_length(living)))
        };

        // `Mob.setSpeed` also sets the forward input to the speed.
        let speed =
            living.get_attribute_value(&Attributes::GENERIC_MOVEMENT_SPEED) * goals.speed.max(1.0);
        let block_friction = f64::from(*LEAST_SLIPPERINESS);
        let acceleration =
            LivingEntity::friction_influenced_speed(speed, block_friction) * speed.min(1.0);
        let world = entity.world.load();
        let fluid_push = super::max_fluid_push_speed(world.dimension.fast_lava);
        let velocity = entity.velocity.load();
        let spawns = mob.audited_spawn_distance();
        let horizontal = velocity.x.hypot(velocity.z) + acceleration + fluid_push + spawns;
        let vertical = velocity.y.abs()
            + living.get_jump_velocity(1.0)
            + living.get_attribute_value(&Attributes::GENERIC_GRAVITY)
            + SURFACE_UPWARD_ACCELERATION
            + fluid_push
            + spawns;

        let mut links = entity_islands::links_of(mob);
        links.extend(goals.links);
        let mut reach = AuditedReach {
            bounding_box: entity.bounding_box.load(),
            motion: (horizontal, vertical),
            entities: goals.entities,
            players: goals.players,
            // Searches also check the nodes next to their furthest ones.
            block_reads: path_length + 1.0,
            route,
            changes_blocks: goals.changes_blocks,
            global: false,
            pushable: true,
            links,
        };
        reach.scan_contact_blocks(&world);
        Some(reach)
    }
}

/// Vanilla LivingEntity.dropFromGiftLootTable: rolls the table at the mob and hands each
/// stack a plugin did not cancel to drop. Returns whether anything was dropped.
pub(crate) fn pick_up_nearby_items(mob: &dyn Mob) {
    let living = &mob.get_mob_entity().living_entity;
    let entity = &living.entity;
    let world = entity.world.load();
    if !mob.can_pick_up_loot(None)
        || !living.is_alive()
        || living.dead.load(Relaxed)
        || !world.level_info.load().game_rules.mob_griefing
    {
        return;
    }
    let reach = mob.get_pickup_reach();
    let area = entity.bounding_box.load().expand(reach.x, reach.y, reach.z);
    for candidate in world.get_entities_at_box(&area) {
        let Some(item) = candidate.get_item_entity() else {
            continue;
        };
        if item.get_entity().is_removed() || item.get_pickup_delay() != 0 {
            continue;
        }
        let stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !stack.is_empty() && mob.wants_to_pick_up(&stack) {
            mob.pick_up_item(item);
        }
    }
}

pub(crate) fn drop_from_gift_loot_table(
    mob: &dyn Mob,
    key: &str,
    mut drop: impl FnMut(ItemStack),
) -> bool {
    let entity = mob.get_entity();
    let world = entity.world.load_full();
    let Some(table) = world.get_loot_table(key) else {
        return false;
    };
    let params = crate::world::loot::LootContextParameters {
        position: Some(entity.pos.load()),
        this_entity: Some(entity.entity_type),
        ..Default::default()
    };
    let drops =
        crate::world::loot::generate_loot_from_handle(&table, mob.get_random().random(), &params);
    let mut dropped = false;
    for stack in drops {
        let mut drop_event =
            crate::plugin::api::events::entity::entity_drop_item::EntityDropItemEvent::new(
                entity.entity_id,
                format!("minecraft:{}", stack.item.registry_key),
                stack.item_count,
            );
        if let Some(server) = world.server.upgrade() {
            server
                .plugin_manager
                .fire_blocking(&server, &mut drop_event);
        }
        if drop_event.cancelled {
            continue;
        }
        drop(stack);
        dropped = true;
    }
    dropped
}

pub trait Mob: EntityBase + Send + Sync {
    /// Client-created hitboxes that only participate in spatial queries and interactions.
    fn collect_sub_entities(&self, _parts: &mut Vec<std::sync::Weak<dyn EntityBase>>) {}

    fn is_sensitive_to_water(&self) -> bool {
        false
    }

    fn is_on_fire(&self) -> bool {
        self.get_entity().is_on_fire()
    }

    /// Brightness at the eyes, from 0 to 1.
    fn get_light_level_dependent_magic_value(&self) -> f32 {
        let entity = self.get_entity();
        entity
            .world
            .load()
            .get_light_level_dependent_magic_value(&entity.get_eye_pos().to_block_pos())
    }

    /// Vanilla `Monster.updateNoActionTime`: bright light speeds up a monster's random despawn.
    fn update_no_action_time(&self) {
        if self.is_monster_class() && self.get_light_level_dependent_magic_value() > 0.5 {
            self.get_mob_entity()
                .living_entity
                .no_action_time
                .fetch_add(2, Relaxed);
        }
    }

    fn mob_can_freeze(&self) -> bool {
        true
    }

    fn get_random(&self) -> rand::rngs::ThreadRng {
        rand::rng()
    }

    /// Whether the species' own tick code stays within the reach `MobEntity` computes.
    fn has_audited_tick(&self) -> bool {
        false
    }

    /// How far outside its box the species' tick code spawns entities this tick.
    fn audited_spawn_distance(&self) -> f64 {
        0.0
    }

    fn can_attack(&self, target: &dyn EntityBase) -> bool {
        self.can_attack_base(target)
    }

    fn can_attack_base(&self, target: &dyn EntityBase) -> bool {
        let target_entity = target.get_entity();
        if target_entity.entity_type == &EntityType::GHAST {
            return false;
        }
        if let Some(tamable) = self.as_tamable()
            && tamable.is_owned_by(&target_entity.entity_uuid)
        {
            return false;
        }
        self.get_mob_entity().living_entity.can_attack(target)
    }

    /// Takes the navigation lock, so callers must not already hold it.
    fn is_navigator_idle(&self) -> bool {
        self.get_mob_entity().steered().navigator().is_idle()
    }

    fn has_line_of_sight(&self, target: &crate::entity::Entity) -> bool {
        let mob_entity = self.get_mob_entity();
        mob_entity
            .sensing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_line_of_sight(&mob_entity.living_entity.entity, target)
    }

    fn requires_custom_persistence(&self) -> bool {
        let entity = self.get_entity();
        entity.has_vehicle() || entity.is_leashed()
    }

    /// Whether daylight burns this mob.
    ///
    /// The `minecraft:burn_in_daylight` entity tag is 26.x only; in 1.21.1 the
    /// burning mobs are the skeleton and zombie families plus phantoms. Husks
    /// and the undead horses stay in the shade on their own.
    fn burns_in_daylight(&self) -> bool {
        let entity_type = self.get_entity().entity_type;
        [
            EntityType::SKELETON,
            EntityType::STRAY,
            EntityType::WITHER_SKELETON,
            EntityType::BOGGED,
            EntityType::ZOMBIE,
            EntityType::ZOMBIE_VILLAGER,
            EntityType::DROWNED,
            EntityType::PHANTOM,
        ]
        .iter()
        .any(|ty| entity_type == ty)
    }

    /// Slot whose item shields the mob from the sun and takes the wear instead.
    fn sun_protection_slot(&self) -> EquipmentSlot {
        EquipmentSlot::HEAD
    }

    fn can_be_leashed(&self) -> bool {
        true
    }

    /// `Mob.removeWhenFarAway`. The vanilla classes that override it map to
    /// `Raider`, `PatrollingMonster` and `Animal` here.
    fn remove_when_far_away(&self, distance_sq: f64) -> bool {
        if let Some(raider) = self.as_raider() {
            return raider::Raider::remove_when_far_away(raider, distance_sq);
        }
        if let Some(patrolling) = self.as_patrolling_monster() {
            return patrol::PatrollingMonster::remove_when_far_away(patrolling, distance_sq);
        }
        self.as_animal().is_none_or(|animal| {
            crate::entity::passive::animal::Animal::remove_when_far_away(animal, distance_sq)
        })
    }

    /// `Mob.shouldDespawnInPeaceful`: monsters vanish on peaceful, pigs of the
    /// Nether and small slimes excepted.
    fn should_despawn_in_peaceful(&self) -> bool {
        !self.get_entity().entity_type.category.is_friendly
    }

    fn mob_can_add_passenger(&self, _passenger: &dyn EntityBase) -> bool {
        !self.get_entity().has_passengers()
    }

    fn mob_dismount_location_for_passenger(&self, _passenger: &Entity) -> Option<Vector3<f64>> {
        None
    }

    fn mob_is_stepping_carefully(&self) -> bool {
        self.get_entity().is_sneaking()
    }

    fn get_max_look_yaw_change(&self) -> f32 {
        10.0
    }

    fn get_max_look_pitch_change(&self) -> f32 {
        40.0
    }

    fn get_max_head_rotation(&self) -> f32 {
        75.0
    }

    fn ticks_look_control(&self) -> bool {
        true
    }

    fn ticks_body_rotation(&self) -> bool {
        true
    }

    /// Vanilla `LookControl.resetXRotOnTick`: the look control levels the pitch each tick.
    fn look_resets_pitch(&self) -> bool {
        true
    }

    fn get_mob_entity(&self) -> &MobEntity;

    fn is_mob_immobile(&self) -> bool {
        self.get_mob_entity().living_entity.is_dead_or_dying()
    }

    /// See [`EntityBase::passenger_attachment_point`].
    fn mob_passenger_attachment_point(
        &self,
        _passenger: &dyn EntityBase,
        _index: usize,
    ) -> Option<Vector3<f64>> {
        None
    }

    fn mob_on_rider_positioned(&self, _passenger: &dyn EntityBase) {}

    fn mob_consume_sound(&self, _stack: &ItemStack) -> Option<pumpkin_data::sound::Sound> {
        None
    }

    fn mob_sound_source(&self) -> pumpkin_data::sound::SoundCategory {
        if self.get_entity().entity_type.category == &pumpkin_data::entity::MobCategory::MONSTER {
            pumpkin_data::sound::SoundCategory::Hostile
        } else {
            pumpkin_data::sound::SoundCategory::Neutral
        }
    }

    fn mob_controlling_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        if self.get_mob_entity().is_no_ai() {
            return None;
        }
        let first = self
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .cloned();
        first.filter(|passenger| passenger.get_mob().is_some() && passenger.can_control_vehicle())
    }

    fn saddled_controlling_passenger(
        &self,
        required_item: Option<&'static pumpkin_data::item::Item>,
    ) -> Option<Arc<dyn EntityBase>> {
        if !self.is_saddled() || self.get_mob_entity().is_no_ai() {
            return None;
        }
        let passenger = self
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .cloned()?;
        if let Some(required) = required_item {
            let player = passenger.get_player()?;
            if player.inventory().held_item().item != required
                && player.inventory().off_hand_item().item != required
            {
                return None;
            }
        }
        Some(passenger)
    }

    fn omnidirectional_air_mover(&self) -> bool {
        false
    }

    /// Extra check a random teleport target must pass for this mob.
    fn can_randomly_teleport_to(&self, _x: f64, _y: f64, _z: f64) -> bool {
        true
    }

    /// Metadata which must accompany this mob whenever it is spawned for a Java client.
    fn mob_java_spawn_metadata(&self, _version: JavaMinecraftVersion) -> Option<Box<[u8]>> {
        None
    }

    fn get_trading_player(&self) -> Option<Arc<Player>> {
        None
    }

    fn clear_trading_player(&self) {}

    fn get_path_aware_entity(&self) -> Option<&dyn PathAwareEntity> {
        None
    }

    fn get_item_steerable(&self) -> Option<&dyn crate::entity::item_steerable::ItemSteerable> {
        None
    }

    fn can_use_non_melee_weapon(&self, _stack: &ItemStack) -> bool {
        false
    }
    fn is_saddled(&self) -> bool {
        false
    }

    fn can_be_saddled(&self) -> bool {
        false
    }

    fn set_saddled(&self, _saddled: bool) {}

    fn check_spawn_obstruction(&self, world: &World) -> bool {
        let entity = self.get_entity();
        !world.contains_any_liquid(entity.bounding_box.load()) && world.is_unobstructed(entity)
    }

    /// Per-mob tick hook called each tick before AI runs. Override for mob-specific logic.
    fn mob_tick(&self, _caller: &dyn EntityBase) {}

    fn mob_max_air_supply(&self) -> i32 {
        crate::entity::breath::MAX_AIR
    }

    fn mob_decrease_air_supply(&self, current: i32) -> i32 {
        let oxygen_bonus = self
            .get_mob_entity()
            .living_entity
            .get_attribute_value(&Attributes::GENERIC_OXYGEN_BONUS);
        if oxygen_bonus <= 0.0 || self.get_random().random::<f64>() < 1.0 / (oxygen_bonus + 1.0) {
            current.wrapping_sub(1)
        } else {
            current
        }
    }

    fn mob_increase_air_supply(&self, current: i32) -> i32 {
        current
            .wrapping_add(crate::entity::breath::AIR_RECOVERY_RATE)
            .min(self.mob_max_air_supply())
    }

    fn mob_is_pushed_by_fluids(&self) -> bool {
        true
    }

    fn mob_is_pushable(&self) -> bool {
        true
    }

    fn can_stand_on_fluid(&self, _fluid: &pumpkin_data::fluid::Fluid) -> bool {
        false
    }

    fn liquid_collision_shape(&self) -> Option<BoundingBox> {
        None
    }

    fn pushes_entities(&self) -> bool {
        true
    }

    /// See [`EntityBase::is_affected_by_blocks`].
    fn mob_is_affected_by_blocks(&self) -> bool {
        self.get_entity().is_affected_by_blocks()
    }

    fn before_mob_ai_step(&self) {}

    fn mob_ai_step(&self) {}

    /// Return true when the mob replaces the entire living entity AI step.
    fn override_ai_step(&self) -> bool {
        false
    }

    fn mob_can_hit(&self) -> bool {
        true
    }

    fn mob_kill(&self, caller: &dyn EntityBase) {
        caller.damage(caller, f32::MAX, DamageType::GENERIC_KILL);
    }

    /// Some bosses advance a separate timer during base tick, before the AI step.
    fn uses_default_death_timer(&self) -> bool {
        true
    }

    fn ticks_navigation(&self) -> bool {
        true
    }

    fn conservative_block_read_radius(&self) -> f64 {
        0.0
    }

    fn fluid_jump_velocity(&self) -> f64 {
        if self
            .get_mob_entity()
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .can_float()
        {
            0.04
        } else {
            0.3
        }
    }

    fn tick_jump_control(&self, jump: bool) {
        self.get_mob_entity()
            .living_entity
            .jumping
            .store(jump, std::sync::atomic::Ordering::SeqCst);
    }

    fn jump_power_multiplier(&self) -> f32 {
        1.0
    }

    fn on_jump_from_ground(&self) {}

    fn travel_in_water(&self, caller: &dyn EntityBase, gravity: f64, falling: bool) {
        self.get_mob_entity()
            .living_entity
            .travel_in_water(caller, gravity, falling);
    }

    fn post_tick(&self) {}

    fn base_tick(&self) {}

    fn travel(&self, _caller: &dyn EntityBase) -> bool {
        false
    }

    fn wants_to_pick_up(&self, stack: &ItemStack) -> bool {
        self.can_hold_item(stack)
    }

    fn get_pickup_reach(&self) -> Vector3<f64> {
        Vector3::new(1.0, 0.0, 1.0)
    }

    fn pick_up_item(&self, _item: &crate::entity::item::ItemEntity) {}

    fn can_pick_up_loot(&self, _brain: Option<&crate::entity::ai::brain::BrainState>) -> bool {
        self.get_mob_entity().can_pick_up_loot()
    }

    fn for_each_game_event_listener(
        &self,
        _visit: &mut dyn FnMut(&dyn crate::world::game_event::GameEventListener),
    ) {
    }

    fn has_global_tick_reach(&self) -> bool {
        false
    }

    /// Retained entities accessed regardless of their distance from the mob.
    fn tick_links(&self) -> Vec<i32> {
        Vec::new()
    }

    /// Additional player search range for the conservative island bound.
    fn player_tick_range(&self) -> f64 {
        0.0
    }

    /// Movement before normal travel that the conservative island bound must include.
    fn additional_tick_movement(&self) -> f64 {
        0.0
    }

    fn mob_considers_entity_as_ally(
        &self,
        _other: &dyn EntityBase,
        _brain: Option<&crate::entity::ai::brain::BrainState>,
    ) -> Option<bool> {
        None
    }

    fn pre_drop_death_loot(&self) {}

    fn drop_inventory(&self) {}

    fn can_dispenser_equip_into_slot(&self, _slot: &EquipmentSlot) -> bool {
        true
    }

    fn can_use_slot(&self, _slot: &EquipmentSlot) -> bool {
        true
    }

    /// Vanilla `Mob.isEquippableInSlot`: whether `stack` may be equipped in `slot`.
    fn is_equippable_in_slot(&self, stack: &ItemStack, slot: &EquipmentSlot) -> bool {
        match slot {
            EquipmentSlot::Saddle(_) => stack.item == &Item::SADDLE,
            EquipmentSlot::Body(_) => {
                stack.item.registry_key.ends_with("_horse_armor") || stack.item == &Item::WOLF_ARMOR
            }
            _ => true,
        }
    }

    fn should_check_fall_damage(&self) -> bool {
        true
    }

    fn calculate_fall_damage(&self, fall_distance: f32, damage_modifier: f32) -> i32 {
        self.get_mob_entity()
            .living_entity
            .base_fall_damage(fall_distance, damage_modifier)
    }

    fn ignores_block_triggers(&self) -> bool {
        false
    }

    fn on_removed(&self) {}

    /// Runs when the mob dies, before the death effects, where vanilla subclasses override `die`.
    fn on_die(&self, _source: Option<&dyn EntityBase>) {}

    fn get_preferred_weapon_type(&self) -> Option<&'static pumpkin_data::tag::Tag> {
        None
    }

    fn set_inventory_slot(&self, _slot: usize, _stack: ItemStack) -> bool {
        false
    }

    fn can_replace_current_item(
        &self,
        new_item: &ItemStack,
        current_item: &ItemStack,
        slot: &EquipmentSlot,
    ) -> bool {
        equipment::can_replace_current_item(
            self.get_mob_entity(),
            self.get_preferred_weapon_type(),
            new_item,
            current_item,
            slot,
        )
    }

    /// Called before damage is applied. Return `false` to cancel the damage entirely.
    /// Used by endermen to dodge projectiles via teleportation.
    fn mob_hurt_server(
        &self,
        _amount: f32,
        _damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        _source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> Option<bool> {
        None
    }

    fn pre_damage(&self, _damage_type: DamageType, _source: Option<&dyn EntityBase>) -> bool {
        true
    }

    fn pre_damage_with_context(
        &self,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        self.pre_damage(damage_type, source)
    }

    fn mob_can_be_seen_as_enemy(&self) -> bool {
        true
    }

    fn on_damage(&self, _damage_type: DamageType, _source: Option<&dyn EntityBase>) {}

    fn on_damage_with_context(
        &self,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        self.on_damage(damage_type, source);
        true
    }

    /// Vanilla `LivingEntity.actuallyHurt`: armor, absorption and health. A mob that overrides it
    /// calls `LivingEntity::actually_hurt` first, like `super.actuallyHurt` in vanilla. Animals lose
    /// their love mode first, as in vanilla `Animal.actuallyHurt`.
    fn actually_hurt(
        &self,
        caller: &dyn EntityBase,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
        damage: f32,
    ) {
        if self.as_animal().is_some() {
            self.get_mob_entity().reset_love_ticks();
        }
        self.get_mob_entity().living_entity.actually_hurt(
            caller,
            damage_type,
            source,
            cause,
            damage,
        );
    }

    /// Called after the base damage attempt, whether or not it applied damage.
    fn post_damage_with_context(
        &self,
        _damage_type: DamageType,
        _source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) {
    }

    fn on_attack(&self, _target: &dyn EntityBase) {}

    /// Vanilla `LivingEntity.doHurtTarget` follow-ups: called after a melee
    /// hit connected (zombies setting their victim alight).
    fn after_melee_hit(&self, _target: &dyn EntityBase) {}

    fn do_hurt_target(&self, target: &dyn EntityBase) -> bool {
        self.get_mob_entity().try_attack(self.get_entity(), target)
    }

    /// Vanilla `LivingEntity.blockedByShield`: an attacker whose hit a shield blocked is knocked
    /// away from `defender`.
    fn blocked_by_shield(&self, defender: &dyn EntityBase) {
        self.get_mob_entity()
            .living_entity
            .blocked_by_shield(defender);
    }

    /// Updates goal control flags based on vehicle and controlling passenger.
    fn update_control_flags(&self) {
        let no_controller = self
            .get_controlling_passenger()
            .is_none_or(|passenger| passenger.get_mob().is_none());
        let mob_entity = self.get_mob_entity();
        let not_in_boat = mob_entity
            .living_entity
            .entity
            .get_vehicle()
            .is_none_or(|vehicle| !(vehicle.as_ref() as &dyn std::any::Any).is::<BoatEntity>());
        let goals = &mob_entity.goals_selector;
        goals.set_control_enabled(Controls::MOVE, no_controller);
        goals.set_control_enabled(Controls::LOOK, no_controller);
        goals.set_control_enabled(Controls::JUMP, no_controller && not_in_boat);
    }

    fn do_push(&self, _entity: &Arc<dyn EntityBase>) {}

    // getArrow in vanilla, lets skeletons change the arrow before it's shot
    fn get_arrow(&self, arrow: ArrowEntity) -> ArrowEntity {
        arrow
    }
    fn on_eating_grass(&self) {}

    fn modify_incoming_damage(&self, amount: f32, _damage_type: DamageType) -> f32 {
        amount
    }

    fn can_attack_with_owner(&self, _target: &dyn EntityBase, _owner: &dyn EntityBase) -> bool {
        true
    }

    fn get_mob_gravity(&self) -> f64 {
        self.get_mob_entity().living_entity.get_gravity()
    }

    fn get_mob_y_velocity_drag(&self) -> Option<f64> {
        None
    }

    fn as_ageable(&self) -> Option<&dyn crate::entity::ageable::AgeableMob> {
        None
    }

    /// turns the mob into a baby. False when it has no baby form.
    fn spawn_as_baby(&self) -> bool {
        self.as_ageable().is_some_and(|ageable| {
            ageable.set_baby(true);
            true
        })
    }

    fn as_custom_sound(&self) -> Option<&dyn crate::entity::custom_sound::CustomSound> {
        None
    }

    fn get_ambient_sound(&self) -> Option<pumpkin_data::sound::Sound> {
        None
    }

    fn get_ambient_sound_interval(&self) -> i32 {
        if self.as_animal().is_some() {
            crate::entity::passive::animal::DEFAULT_AMBIENT_SOUND_INTERVAL
        } else {
            MobEntity::DEFAULT_AMBIENT_SOUND_INTERVAL
        }
    }

    fn play_ambient_sound(&self) {
        if let Some(sound) = self.get_ambient_sound() {
            self.make_sound(sound);
        }
    }

    fn make_sound(&self, sound: pumpkin_data::sound::Sound) {
        let custom_sound = self.as_custom_sound();
        let living_entity = &self.get_mob_entity().living_entity;
        living_entity.make_sound(
            sound,
            custom_sound.map_or_else(
                || self.sound_source(),
                crate::entity::custom_sound::CustomSound::sound_category,
            ),
            custom_sound.map_or(1.0, crate::entity::custom_sound::CustomSound::sound_volume),
            custom_sound.map_or_else(
                || living_entity.get_pitch(),
                crate::entity::custom_sound::CustomSound::voice_pitch,
            ),
        );
    }

    fn play_entity_sound(&self, sound: pumpkin_data::sound::Sound, volume: f32, pitch: f32) {
        let entity = self.get_entity();
        if !entity.is_silent() {
            let category = self.as_custom_sound().map_or(
                pumpkin_data::sound::SoundCategory::Neutral,
                crate::entity::custom_sound::CustomSound::sound_category,
            );
            entity
                .world
                .load()
                .play_sound_fine(sound, category, &entity.pos.load(), volume, pitch);
        }
    }

    fn reset_ambient_sound_time(&self) {
        self.get_mob_entity()
            .ambient_sound_time
            .store(-self.get_ambient_sound_interval(), Relaxed);
    }

    fn tick_ambient_sound(&self) {
        let mob = self.get_mob_entity();
        if mob.living_entity.is_alive()
            && self.get_random().random_range(0..1000)
                < mob.ambient_sound_time.fetch_add(1, Relaxed)
        {
            self.reset_ambient_sound_time();
            self.play_ambient_sound();
        }
    }

    fn as_schooling_fish(
        &self,
    ) -> Option<&dyn crate::entity::passive::abstract_schooling_fish::AbstractSchoolingFish> {
        None
    }

    fn as_bucketable(&self) -> Option<&dyn crate::entity::bucketable::Bucketable> {
        None
    }

    fn as_shearable(&self) -> Option<&dyn crate::entity::shearable::Shearable> {
        None
    }

    fn as_fish(&self) -> Option<&dyn crate::entity::passive::abstract_fish::AbstractFish> {
        None
    }

    fn as_animal(&self) -> Option<&dyn crate::entity::passive::animal::Animal> {
        None
    }

    /// Vanilla `HasCustomInventoryScreen.openCustomInventoryScreen`, opened
    /// by the player command packet while riding. Does nothing by default.
    fn open_custom_inventory_screen(&self, _player: &Arc<crate::entity::player::Player>) {}

    fn as_abstract_horse(
        &self,
    ) -> Option<&dyn crate::entity::passive::abstract_horse::AbstractHorse> {
        None
    }

    /// Vanilla `PathNavigation.isStableDestination`, for navigations a mob customizes.
    fn is_stable_destination(&self, world: &World, pos: &BlockPos) -> bool {
        self.get_mob_entity()
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_stable_destination(world, pos)
    }

    /// How much this mob likes standing on `pos`, used to rank stroll candidates.
    fn get_walk_target_value(&self, pos: &BlockPos) -> f32 {
        self.as_animal()
            .map_or(0.0, |animal| animal.animal_walk_target_value(pos))
    }

    fn as_tamable(&self) -> Option<&dyn crate::entity::passive::tamable::TamableAnimal> {
        None
    }

    fn as_cat(&self) -> Option<&crate::entity::passive::cat::CatEntity> {
        None
    }

    fn as_patrolling_monster(&self) -> Option<&dyn patrol::PatrollingMonster> {
        None
    }

    fn as_raider(&self) -> Option<&dyn raider::Raider> {
        None
    }

    fn as_zombie(&self) -> Option<&zombie::ZombieEntityBase> {
        None
    }

    fn as_strider(&self) -> Option<&crate::entity::passive::strider::StriderEntity> {
        None
    }

    fn on_offspring_spawned_from_egg(&self, _spawner: &Player, _offspring: &dyn Mob) {}

    /// Runs after this mob was positioned on its vehicle.
    fn mob_ride_tick(&self) {}

    /// How much faster a spear rider charges on this mount.
    fn charge_speed_modifier(&self) -> f32 {
        1.0
    }

    /// Whether this monster keeps `player` from sleeping nearby.
    fn is_preventing_player_rest(&self, _player: &dyn EntityBase) -> bool {
        true
    }

    /// Called on the entity credited with a kill; `false` skips the victim's death loot.
    fn killed_entity(&self, _killed: &dyn EntityBase) -> bool {
        true
    }

    /// Must return `Some(self)` for every `NeutralMob` implementor. Not compiler-enforced.
    fn as_neutral(&self) -> Option<&dyn neutral::NeutralMob> {
        None
    }

    /// Whether this mob is allowed to pick up and hold `stack`.
    fn can_hold_item(&self, _stack: &ItemStack) -> bool {
        true
    }

    /// How this mob treats players by default. Derived, no per-mob data.
    fn temperament(&self) -> Temperament {
        Temperament::classify(
            self.as_neutral().is_some(),
            self.get_entity().entity_type.category,
        )
    }

    fn as_iron_golem(&self) -> Option<&crate::entity::passive::iron_golem::IronGolemEntity> {
        None
    }

    fn as_crossbow_attack_mob(&self) -> Option<&dyn crossbow_attack_mob::CrossbowAttackMob> {
        None
    }

    /// Vanilla `Mob.finalizeSpawn`, run before the mob enters the world on spawns that
    /// vanilla finalizes. Overrides call `finalize_spawn_base` first. Riders queued with
    /// `add_pending_rider` are added by the world together with the mob.
    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        group_data: Option<spawn::SpawnGroupData>,
    ) -> Option<spawn::SpawnGroupData> {
        self.default_finalize_spawn(world, group_data)
    }

    /// The `finalize_spawn` of mobs without their own, for overrides that extend it.
    fn default_finalize_spawn(
        &self,
        _world: &Arc<World>,
        group_data: Option<spawn::SpawnGroupData>,
    ) -> Option<spawn::SpawnGroupData> {
        self.finalize_spawn_super(group_data)
    }

    fn finalize_spawn_super(
        &self,
        group_data: Option<spawn::SpawnGroupData>,
    ) -> Option<spawn::SpawnGroupData> {
        if let Some(ageable) = self.as_ageable() {
            return ageable.finalize_ageable_spawn(group_data);
        }
        self.get_mob_entity().finalize_spawn_base();
        group_data
    }

    fn is_max_group_size_reached(&self, _group_size: i32) -> bool {
        false
    }

    fn populate_default_equipment_slots(
        &self,
        _world: &Arc<World>,
        difficulty: &crate::entity::mob::equipment::RegionalDifficulty,
    ) {
        if rand::random::<f32>()
            < MobEntity::MAX_WEARING_ARMOR_CHANCE * difficulty.special_multiplier
        {
            let mut armor_type = rand::random_range(0..2);
            for _ in 1..=3 {
                if rand::random::<f32>() < MobEntity::WEARING_ARMOR_UPGRADE_MATERIAL_CHANCE {
                    armor_type += 1;
                }
            }

            let partial_chance = if difficulty.base_difficulty == Difficulty::Hard {
                0.1f32
            } else {
                0.25f32
            };

            let living = &self.get_mob_entity().living_entity;
            let mut equipment = living
                .entity_equipment
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut first = true;

            for slot in &MobEntity::EQUIPMENT_POPULATION_ORDER {
                let current = equipment.get(slot);
                if !first && rand::random::<f32>() < partial_chance {
                    break;
                }
                first = false;
                if current.is_empty()
                    && let Some(item) = MobEntity::get_equipment_for_slot(slot, armor_type)
                {
                    equipment.put(slot, ItemStack::new(1, item));
                }
            }
        }
    }

    fn populate_default_equipment_enchantments(
        &self,
        difficulty: &crate::entity::mob::equipment::RegionalDifficulty,
    ) {
        self.enchant_spawned_weapon(difficulty);
        for slot in &MobEntity::EQUIPMENT_POPULATION_ORDER {
            self.enchant_spawned_armor(slot, difficulty);
        }
    }

    fn enchant_spawned_weapon(
        &self,
        difficulty: &crate::entity::mob::equipment::RegionalDifficulty,
    ) {
        self.enchant_spawned_equipment(
            &EquipmentSlot::MAIN_HAND,
            MobEntity::MAX_ENCHANTED_WEAPON_CHANCE,
            difficulty,
        );
    }

    fn enchant_spawned_armor(
        &self,
        slot: &EquipmentSlot,
        difficulty: &crate::entity::mob::equipment::RegionalDifficulty,
    ) {
        self.enchant_spawned_equipment(slot, MobEntity::MAX_ENCHANTED_ARMOR_CHANCE, difficulty);
    }

    fn enchant_spawned_equipment(
        &self,
        slot: &EquipmentSlot,
        chance: f32,
        difficulty: &crate::entity::mob::equipment::RegionalDifficulty,
    ) {
        let living = &self.get_mob_entity().living_entity;
        let mut equipment = living
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stack) = equipment.equipment.get_mut(slot)
            && !stack.is_empty()
            && rand::random::<f32>() < chance * difficulty.special_multiplier
        {
            crate::entity::mob::equipment::apply_vanilla_enchantments(
                stack,
                slot,
                difficulty.special_multiplier,
            );
        }
    }

    /// Runs after navigation and before the movement controls, where vanilla ticks a mob's brain.
    fn custom_server_ai_step(&self, _caller: &dyn EntityBase) {}

    /// Moves the mob for this tick in place of the usual walking and swimming
    /// physics, returning whether it did; vanilla mobs that override `travel`.
    fn custom_travel(&self, _caller: &dyn EntityBase) -> bool {
        false
    }

    /// Vanilla `Drowned.wantsToSwim`: whether the mob belongs under the surface right
    /// now. Only the drowned answers anything but `false`.
    fn wants_to_swim(&self) -> bool {
        false
    }

    /// Vanilla `Drowned.isSearchingForLand`, which its swim-up and beach goals set to
    /// make it swim up while it looks for somewhere to come ashore.
    fn is_searching_for_land(&self) -> bool {
        false
    }

    /// Sets what [`Mob::is_searching_for_land`] reads. Interior mutability, because the
    /// goals only ever hold `&dyn Mob`.
    fn set_searching_for_land(&self, _searching: bool) {}

    /// Builds this mob's brain from its saved memories; goal mobs keep the brain-dead default.
    fn make_brain(&self, _packed: &PackedMemories) -> Brain {
        Brain::default()
    }

    fn mob_write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn mob_read_nbt(&self, _nbt: &NbtCompound) {}

    /// Hook called when a custom name is applied to this mob (vanilla `Entity.setCustomName`).
    fn on_custom_name_changed(&self, _name: &pumpkin_util::text::TextComponent) {}

    fn mob_remove_nbt(&self, _removed: &[Box<str>]) {}

    /// Drops a target the mob is not allowed to attack, such as a creative player.
    fn as_valid_target(&self, target: Option<Arc<dyn EntityBase>>) -> Option<Arc<dyn EntityBase>> {
        let target = target?;
        if !EntityPredicate::ExceptCreativeOrSpectator.test(target.get_entity()) {
            return None;
        }
        self.can_attack(target.as_ref()).then_some(target)
    }

    /// Set or clear the mob's target through `EntityTargetEvent`.
    /// Returns `false` when a plugin cancelled the change.
    fn set_mob_target(&self, target: Option<Arc<dyn EntityBase>>, reason: TargetReason) -> bool {
        let mob = self.get_mob_entity();
        let mut target = self.as_valid_target(target);
        let target_id = target.as_ref().map(|t| t.get_entity().entity_id);
        // Unchanged: refresh the handle, no event.
        if mob.get_target().map(|t| t.get_entity().entity_id) == target_id {
            self.apply_mob_target(target);
            return true;
        }
        let world = mob.living_entity.entity.world.load_full();
        if let Some(server) = world.server.upgrade() {
            let mut event =
                EntityTargetEvent::new(mob.living_entity.entity.entity_id, target_id, reason);
            server.plugin_manager.fire_blocking(&server, &mut event);
            if event.cancelled {
                return false;
            }
            if event.target_id != target_id {
                target = event
                    .target_id
                    .and_then(|id| world.get_entity_by_id(id))
                    .filter(|entity| entity.get_living_entity().is_some());
            }
        }
        self.apply_mob_target(target);
        true
    }

    /// Stores an approved target. Override for side effects of a target change.
    fn apply_mob_target(&self, target: Option<Arc<dyn EntityBase>>) {
        *self
            .get_mob_entity()
            .target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            target.as_ref().map(Arc::downgrade);
    }

    fn mob_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        self.get_mob_entity()
            .mob_interact(player, item_stack, self.can_be_leashed())
    }

    fn mob_interact_with_hand(
        &self,
        _player: &Arc<Player>,
        _item_stack: &mut ItemStack,
        _hand: pumpkin_util::Hand,
    ) -> Option<bool> {
        None
    }

    /// Fires `EntityTameEvent` for a successful taming roll. `false`: a plugin refused.
    fn approve_taming(&self, player: &Arc<Player>) -> bool {
        let mob = self.get_mob_entity();
        let Some(server) = mob.living_entity.entity.world.load().server.upgrade() else {
            return true;
        };
        let mut event = crate::plugin::api::events::entity::entity_tame::EntityTameEvent::new(
            mob.living_entity.entity.entity_id,
            player.clone(),
        );
        server.plugin_manager.fire_blocking(&server, &mut event);
        !event.cancelled
    }

    /// Called on a newborn for each online player who fed its parents. Foxes trust them.
    fn on_bred_by(&self, _player: Uuid) {}

    /// Fires `EntityBreedEvent` before the child spawns. `None`: a plugin cancelled,
    /// else the experience to drop.
    fn approve_breeding(&self, father_id: i32, child_id: i32, experience: i32) -> Option<i32> {
        let mob = self.get_mob_entity();
        let Some(server) = mob.living_entity.entity.world.load().server.upgrade() else {
            return Some(experience);
        };
        let mut event = crate::plugin::api::events::entity::entity_breed::EntityBreedEvent::new(
            father_id,
            mob.living_entity.entity.entity_id,
            child_id,
            experience,
        );
        server.plugin_manager.fire_blocking(&server, &mut event);
        (!event.cancelled).then_some(event.experience)
    }

    fn dye(
        &self,
        color: crate::plugin::api::events::entity::entity_dye::DyeColor,
        player: Option<&Arc<Player>>,
    ) {
        let mob = self.get_mob_entity();
        let mut event = crate::plugin::api::events::entity::entity_dye::EntityDyeEvent::new(
            mob.living_entity.entity.entity_id,
            color,
            player.cloned(),
        );
        if let Some(server) = mob.living_entity.entity.world.load().server.upgrade() {
            server.plugin_manager.fire_blocking(&server, &mut event);
        }
    }

    /// Fires `EntityEnterLoveModeEvent`. `None`: a plugin cancelled, else the love ticks.
    fn approve_love(&self, human_entity_id: Option<i32>, ticks_in_love: i32) -> Option<i32> {
        let mob = self.get_mob_entity();
        let Some(server) = mob.living_entity.entity.world.load().server.upgrade() else {
            return Some(ticks_in_love);
        };
        let mut event = crate::plugin::api::events::entity::entity_enter_love_mode::EntityEnterLoveModeEvent::new(
            mob.living_entity.entity.entity_id,
            human_entity_id,
            ticks_in_love,
        );
        server.plugin_manager.fire_blocking(&server, &mut event);
        (!event.cancelled).then_some(event.ticks_in_love)
    }

    fn transform(&self, new_entity_id: i32, transform_reason: String) {
        let mob = self.get_mob_entity();
        let mut event =
            crate::plugin::api::events::entity::entity_transform::EntityTransformEvent::new(
                mob.living_entity.entity.entity_id,
                new_entity_id,
                transform_reason,
            );
        if let Some(server) = mob.living_entity.entity.world.load().server.upgrade() {
            server.plugin_manager.fire_blocking(&server, &mut event);
        }
    }

    fn break_door(&self, block_pos: BlockPos) {
        let mob = self.get_mob_entity();
        let mut event =
            crate::plugin::api::events::entity::entity_break_door::EntityBreakDoorEvent::new(
                mob.living_entity.entity.entity_id,
                block_pos,
            );
        if let Some(server) = mob.living_entity.entity.world.load().server.upgrade() {
            server.plugin_manager.fire_blocking(&server, &mut event);
        }
    }

    fn enter_block(&self, block_pos: BlockPos) {
        let mob = self.get_mob_entity();
        let mut event =
            crate::plugin::api::events::entity::entity_enter_block::EntityEnterBlockEvent::new(
                mob.living_entity.entity.entity_id,
                block_pos,
            );
        if let Some(server) = mob.living_entity.entity.world.load().server.upgrade() {
            server.plugin_manager.fire_blocking(&server, &mut event);
        }
    }

    fn interact(&self, block_pos: BlockPos) {
        let mob = self.get_mob_entity();
        let mut event =
            crate::plugin::api::events::entity::entity_interact::EntityInteractEvent::new(
                mob.living_entity.entity.entity_id,
                block_pos,
            );
        if let Some(server) = mob.living_entity.entity.world.load().server.upgrade() {
            server.plugin_manager.fire_blocking(&server, &mut event);
        }
    }

    fn place_block(&self, block_pos: BlockPos, block_name: String) {
        let mob = self.get_mob_entity();
        let mut event = crate::plugin::api::events::entity::entity_place::EntityPlaceEvent::new(
            mob.living_entity.entity.entity_id,
            block_pos,
            block_name,
        );
        if let Some(server) = mob.living_entity.entity.world.load().server.upgrade() {
            server.plugin_manager.fire_blocking(&server, &mut event);
        }
    }

    fn mob_player_collision(&self, _player: &Arc<Player>) {}

    fn get_owner_uuid(&self) -> Option<Uuid> {
        self.as_tamable()
            .and_then(crate::entity::passive::tamable::TamableAnimal::get_owner)
    }

    /// The sitting pose, see [`Self::ordered_to_sit`] for the command.
    fn is_sitting(&self) -> bool {
        self.as_tamable()
            .is_some_and(crate::entity::passive::tamable::TamableAnimal::is_in_sitting_pose)
    }

    fn ordered_to_sit(&self) -> bool {
        self.as_tamable()
            .is_some_and(crate::entity::passive::tamable::TamableAnimal::is_ordered_to_sit)
    }

    fn is_tamed(&self) -> bool {
        self.as_tamable()
            .is_some_and(crate::entity::passive::tamable::TamableAnimal::is_tame)
    }

    fn get_base_experience_reward(&self) -> u32 {
        self.get_entity().entity_type.experience_reward
    }

    /// Vanilla `instanceof Monster`. No ageable mob is one, which keeps zombie horses
    /// and camel husks out despite their category. Monster category mobs that extend
    /// `Mob` or `AbstractGolem` instead (ghast, phantom, shulker, ender dragon, slimes)
    /// override this.
    fn is_monster_class(&self) -> bool {
        self.as_ageable().is_none()
            && self.get_entity().entity_type.category == &pumpkin_data::entity::MobCategory::MONSTER
    }

    /// Vanilla `shouldDropLoot`: monsters ignore the baby check.
    fn should_drop_loot(&self) -> bool {
        let living = &self.get_mob_entity().living_entity;
        if self.is_monster_class() {
            living
                .entity
                .world
                .load()
                .level_info
                .load()
                .game_rules
                .mob_drops
        } else {
            living.should_drop_loot()
        }
    }

    fn should_drop_experience(&self) -> bool {
        self.is_monster_class() || self.get_mob_entity().living_entity.should_drop_experience()
    }

    fn mob_get_component(
        &self,
        _component: pumpkin_data::data_component::DataComponent,
    ) -> Option<Box<dyn pumpkin_data::data_component_impl::DataComponentImpl>> {
        None
    }
    fn mob_init_data_tracker(&self) {
        let entity = self.get_entity();
        let is_baby = entity.age.load(std::sync::atomic::Ordering::Relaxed) < 0;
        if is_baby {
            entity.set_synced_data(tracked_data::animal_entity::DATA_BABY_ID, true);
        }
    }

    fn mob_set_variant_name(&self, _name: &str) {}
    fn mob_apply_implicit_component(
        &self,
        _component: pumpkin_data::data_component::DataComponent,
        _value: &str,
    ) {
    }
    fn mob_set_sound_variant_name(&self, _name: &str) {}

    fn can_push_entity(&self, _other: &dyn EntityBase) -> bool {
        true
    }

    fn can_fly_to_owner(&self) -> bool {
        false
    }
    fn mob_on_lightning_strike(
        &self,
        caller: &dyn EntityBase,
        lightning: &crate::entity::lightning::LightningBoltEntity,
    ) {
        self.get_mob_entity()
            .living_entity
            .on_lightning_strike(caller, lightning);
    }
}
impl<T: Mob + Send + 'static> EntityBase for T {
    fn can_add_passenger(&self, passenger: &dyn EntityBase) -> bool {
        self.mob_can_add_passenger(passenger)
    }

    fn dismount_location_for_passenger(&self, passenger: &Entity) -> Option<Vector3<f64>> {
        self.mob_dismount_location_for_passenger(passenger)
    }

    fn is_stepping_carefully(&self) -> bool {
        self.mob_is_stepping_carefully()
    }
    fn get_mob(&self) -> Option<&dyn Mob> {
        Some(self)
    }

    fn is_pushed_by_fluids(&self) -> bool {
        self.mob_is_pushed_by_fluids()
    }

    fn can_be_seen_as_enemy(&self) -> bool {
        self.mob_can_be_seen_as_enemy() && self.is_visible_and_vulnerable()
    }
    fn is_pushable(&self) -> bool {
        self.mob_is_pushable() && self.get_mob_entity().living_entity.is_pushable()
    }

    fn on_lightning_strike(
        &self,
        caller: &dyn EntityBase,
        lightning: &crate::entity::lightning::LightningBoltEntity,
    ) {
        self.mob_on_lightning_strike(caller, lightning);
    }

    fn get_item_steerable(&self) -> Option<&dyn crate::entity::item_steerable::ItemSteerable> {
        Mob::get_item_steerable(self)
    }

    fn init_data_tracker(&self) {
        self.mob_init_data_tracker();
        let world = self.get_mob_entity().living_entity.entity.world.load();
        crate::entity::mob::equipment::equip_mob_on_spawn(self as &dyn EntityBase, &world);

        let entity_name = self.get_entity().entity_type.resource_name;
        if let Some(def) = crate::entity::mob::equipment::EQUIPMENT_REGISTRY.get(entity_name)
            && def.can_pick_up_loot
        {
            let difficulty = crate::entity::mob::equipment::RegionalDifficulty::at(
                &world,
                self.get_entity().pos.load(),
            );
            let pickup_chance = 0.55 * difficulty.special_multiplier;
            self.get_mob_entity()
                .set_can_pick_up_loot(rand::random::<f32>() < pickup_chance);
        }
    }

    fn set_variant_name(&self, name: &str) {
        self.mob_set_variant_name(name);
    }

    fn apply_implicit_component(
        &self,
        component: pumpkin_data::data_component::DataComponent,
        value: &str,
    ) {
        self.mob_apply_implicit_component(component, value);
    }

    fn set_sound_variant_name(&self, name: &str) {
        self.mob_set_sound_variant_name(name);
    }

    #[allow(clippy::too_many_lines)]
    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        let mob_entity = self.get_mob_entity();
        mob_entity.process_navigation_updates();
        mob_entity.living_entity.entity.tick_leash();
        sun_burn::tick(self);

        if mob_entity.breeding_cooldown.load(Relaxed) > 0 {
            mob_entity.breeding_cooldown.fetch_sub(1, Relaxed);
        }

        if self.as_animal().is_some() && self.as_ageable().is_some_and(|a| a.get_age() != 0) {
            mob_entity.reset_love_ticks();
        }

        if mob_entity.love_ticks.load(Relaxed) > 0 {
            let ticks = mob_entity.love_ticks.fetch_sub(1, Relaxed);
            if ticks % 10 == 0 {
                let entity = &mob_entity.living_entity.entity;
                let pos = entity.pos.load();
                let world = entity.world.load();
                world.spawn_particle(
                    pos + Vector3::new(0.0, f64::from(entity.height()) + 0.5, 0.0),
                    Vector3::new(0.5, 0.5, 0.5),
                    1.0,
                    1,
                    pumpkin_data::particle::Particle::Heart,
                );
            }
        }

        mob_entity.check_despawn(self);
        if mob_entity.living_entity.entity.is_removed() {
            return;
        }

        if let Some(neutral) = self.as_neutral()
            && !neutral.updates_anger_in_ai_step()
        {
            neutral.update_persistent_anger();
        }

        self.mob_tick(caller);
        if mob_entity.living_entity.entity.is_removed() {
            return;
        }

        mob_entity.living_entity.tick(caller, server);
        self.post_tick();
        if mob_entity.living_entity.entity.tick_count.load(Relaxed)
            % MobEntity::CONTROL_FLAGS_UPDATE_INTERVAL
            == 0
        {
            self.update_control_flags();
        }
    }

    fn is_collidable(&self, _entity: Option<Box<dyn EntityBase>>) -> bool {
        true
    }

    fn kill(&self, caller: &dyn EntityBase) {
        self.mob_kill(caller);
    }

    fn can_hit(&self) -> bool {
        self.mob_can_hit()
    }

    fn damage_with_context(
        &self,
        caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        if let Some(handled) = self.mob_hurt_server(amount, damage_type, position, source, cause) {
            return handled;
        }
        // pre_damage hook: allows mobs to dodge/cancel damage (e.g. enderman projectile dodge)
        if !self.pre_damage_with_context(damage_type, source, cause) {
            return false;
        }
        // Mob-specific damage modifier (e.g. shulker armor when closed).
        let amount = self.modify_incoming_damage(amount, damage_type);
        let damaged = self.get_mob_entity().living_entity.damage_with_context(
            caller,
            amount,
            damage_type,
            position,
            source,
            cause,
        );
        self.post_damage_with_context(damage_type, source, cause);
        if damaged {
            return self.on_damage_with_context(damage_type, source, cause);
        }
        damaged
    }

    fn interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        self.mob_interact(player, item_stack)
            || self
                .as_ageable()
                .is_some_and(|ageable| ageable.ageable_interact(player, item_stack))
    }

    fn interact_with_hand(
        &self,
        player: &Arc<Player>,
        item_stack: &mut ItemStack,
        hand: pumpkin_util::Hand,
    ) -> Option<bool> {
        self.mob_interact_with_hand(player, item_stack, hand)
    }

    fn on_player_collision(&self, player: &Arc<Player>) {
        self.mob_player_collision(player);
    }

    fn get_entity(&self) -> &Entity {
        &self.get_mob_entity().living_entity.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        Some(&self.get_mob_entity().living_entity)
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn is_in_love(&self) -> bool {
        self.get_mob_entity().is_in_love()
    }

    fn is_breeding_ready(&self) -> bool {
        self.get_mob_entity().is_breeding_ready()
    }

    fn reset_love(&self) {
        self.get_mob_entity().reset_love_ticks();
    }

    fn set_breeding_cooldown(&self, ticks: i32) {
        if let Some(ageable) = self.as_ageable() {
            ageable.set_age(ticks);
        } else {
            self.get_mob_entity()
                .breeding_cooldown
                .store(ticks, Relaxed);
        }
    }

    fn is_panicking(&self) -> bool {
        self.get_path_aware_entity()
            .is_some_and(PathAwareEntity::is_panicking)
            || self
                .get_mob_entity()
                .goals_selector
                .is_running::<crate::entity::ai::goal::escape_danger::EscapeDangerGoal>()
            || self
                .get_mob_entity()
                .brain_has_memory_value(crate::entity::ai::brain::memory::types::IS_PANICKING.id())
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        self.get_mob_entity().write_mob_nbt(self, nbt);
        if let Some(ageable) = self.as_ageable() {
            ageable.write_ageable_nbt(nbt);
        }
        if let Some(animal) = self.as_animal() {
            animal.write_animal_nbt(nbt);
        }
        if let Some(tamable) = self.as_tamable() {
            tamable.write_tamable_nbt(nbt);
        }
        if let Some(neutral) = self.as_neutral() {
            neutral.write_anger_nbt(nbt);
        }
        self.mob_write_nbt(nbt);
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.get_mob_entity().read_mob_nbt(nbt);
        if let Some(brain) = nbt.get_compound("Brain") {
            let rebuilt = self.make_brain(&PackedMemories::from_nbt(brain));
            self.get_mob_entity().set_brain(rebuilt);
        }
        if let Some(ageable) = self.as_ageable() {
            ageable.read_ageable_nbt(nbt);
        }
        if let Some(animal) = self.as_animal() {
            animal.read_animal_nbt(nbt);
        }
        if let Some(tamable) = self.as_tamable() {
            tamable.read_tamable_nbt(nbt);
        }
        if let Some(neutral) = self.as_neutral() {
            neutral.read_anger_nbt(nbt);
        }
        self.mob_read_nbt(nbt);
    }

    fn remove_custom_nbt(&self, removed: &[Box<str>]) {
        self.mob_remove_nbt(removed);
    }

    fn get_gravity(&self) -> f64 {
        self.get_mob_gravity()
    }

    fn get_y_velocity_drag(&self) -> Option<f64> {
        self.get_mob_y_velocity_drag()
    }

    fn is_flutterer(&self) -> bool {
        self.omnidirectional_air_mover()
    }

    fn is_immobile(&self) -> bool {
        self.is_mob_immobile()
    }

    fn get_controlling_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        self.mob_controlling_passenger()
    }

    fn passenger_attachment_point(
        &self,
        passenger: &dyn EntityBase,
        index: usize,
    ) -> Option<Vector3<f64>> {
        self.mob_passenger_attachment_point(passenger, index)
    }

    fn on_rider_positioned(&self, passenger: &dyn EntityBase) {
        self.mob_on_rider_positioned(passenger);
    }

    fn sound_source(&self) -> pumpkin_data::sound::SoundCategory {
        self.mob_sound_source()
    }

    fn get_experience_reward(&self, _killer: Option<&dyn EntityBase>) -> u32 {
        // TODO: apply enchantment processing like in vanilla
        Mob::get_base_experience_reward(self)
    }

    fn should_drop_loot(&self) -> bool {
        Mob::should_drop_loot(self)
    }

    fn should_drop_experience(&self) -> bool {
        Mob::should_drop_experience(self)
    }

    fn get_base_experience_reward(&self) -> u32 {
        Mob::get_base_experience_reward(self)
    }
}

#[expect(dead_code)]
const DEFAULT_PATHFINDING_FAVOR: f32 = 0.0;

pub trait PathAwareEntity: Mob + Send + Sync {
    fn get_pathfinding_favor(&self, _block_pos: BlockPos, _world: Arc<World>) -> f32 {
        0.0
    }

    // TODO: missing SpawnReason attribute
    fn can_spawn(&self, world: Arc<World>) -> bool {
        self.get_pathfinding_favor(
            self.get_mob_entity().living_entity.entity.block_pos.load(),
            world,
        ) >= 0.0
    }

    fn is_navigation(&self) -> bool {
        !self.get_mob_entity().steered().navigator().is_idle()
    }

    // TODO: implement
    fn is_panicking(&self) -> bool {
        false
    }

    fn should_follow_leash(&self) -> bool {
        true
    }

    fn on_short_leash_tick(&self) {
        // TODO: implement
    }

    fn before_leash_tick(&self) {
        // TODO: implement
    }

    fn get_follow_leash_speed(&self) -> f32 {
        1.0
    }
}

pub trait RangedAttackMob: Mob + Send + Sync {
    fn perform_ranged_attack(&self, target: &Arc<dyn EntityBase>, power: f32);
}

#[cfg(test)]
mod navigation_update_tests {
    use super::*;
    use crate::entity::ai::{
        goal::Goal,
        pathfinder::{node::Node, path::Path},
        test_support::world,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn route(target: i32) -> Path {
        let mut path = Path::new(
            vec![
                Node::new(BlockPos::new(0, 64, 0)),
                Node::new(BlockPos::new(4, 64, 0)),
                Node::new(BlockPos::new(target, 64, 0)),
            ],
            BlockPos::new(target, 64, 0),
            true,
        );
        path.set_next_node_index(1);
        path
    }

    fn mob(world: Arc<World>) -> MobEntity {
        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age = 21;
        let mob = MobEntity::new(Entity::new(
            world,
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::BAT,
        ));
        let mut navigator = mob
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *navigator = Navigator::flying();
        navigator.move_to_path(Some(route(8)), 1.0, &mob.living_entity);
        drop(navigator);
        mob
    }

    #[tokio::test]
    async fn contended_notifications_survive_and_drain_for_no_ai_mobs() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let mob = mob(world.clone());
        mob.set_no_ai(true);
        let before = {
            let navigator = mob
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sequence = world
                .navigation_change_sequence
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            mob.on_navigation_block_changed(BlockPos::new(4, 64, 0), world.uuid, sequence);
            navigator.get_path().map(Path::get_next_node_index)
        };
        assert_eq!(before, Some(1));
        mob.process_navigation_updates();
        let index = mob
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_path()
            .map(Path::get_next_node_index);
        world.level.shutdown().await;
        assert_eq!(index, Some(0));
        assert!(mob.is_no_ai());
        Ok(())
    }

    struct Probe(MobEntity);

    impl Mob for Probe {
        fn get_mob_entity(&self) -> &MobEntity {
            &self.0
        }
    }

    struct ChangeRouteBlock;

    impl Goal for ChangeRouteBlock {
        fn can_start(&mut self, _mob: &dyn Mob) -> bool {
            true
        }

        fn tick(&mut self, mob: &dyn Mob) {
            let mob = mob.get_mob_entity();
            let _navigator = mob
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let world = mob.living_entity.entity.world.load();
            let sequence = world
                .navigation_change_sequence
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            mob.on_navigation_block_changed(BlockPos::new(4, 64, 0), world.uuid, sequence);
        }
    }

    struct ReadRoute(Arc<std::sync::Mutex<Option<usize>>>);

    impl Goal for ReadRoute {
        fn can_start(&mut self, _mob: &dyn Mob) -> bool {
            true
        }

        fn tick(&mut self, mob: &dyn Mob) {
            *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = mob
                .get_mob_entity()
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_path()
                .map(Path::get_next_node_index);
        }
    }

    #[tokio::test]
    async fn later_goals_see_routes_recomputed_by_an_earlier_goal() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let mob = Probe(mob(world.clone()));
        let seen = Arc::new(std::sync::Mutex::new(None));
        mob.0.add_goal(0, ChangeRouteBlock);
        mob.0.add_goal(1, ReadRoute(seen.clone()));

        mob.0.server_ai_step(&mob, &mob);
        world.level.shutdown().await;

        assert_eq!(
            *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some(0)
        );
        Ok(())
    }

    #[tokio::test]
    async fn explicit_routes_supersede_older_notifications_including_equal_routes() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let mob = mob(world.clone());
        for target in [8, 10] {
            let mut navigator = mob
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sequence = world
                .navigation_change_sequence
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            mob.on_navigation_block_changed(BlockPos::new(4, 64, 0), world.uuid, sequence);
            navigator.move_to_path(Some(route(target)), 1.0, &mob.living_entity);
            drop(navigator);
            mob.process_navigation_updates();
            let navigator = mob
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(navigator.get_path().map(Path::get_next_node_index), Some(1));
            assert_eq!(
                navigator.get_path().map(Path::get_target),
                Some(BlockPos::new(target, 64, 0))
            );
        }
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn notifications_from_an_old_world_do_not_touch_a_new_world_route() -> TestResult {
        let first_folder = tempfile::tempdir()?;
        let second_folder = tempfile::tempdir()?;
        let first = world(&first_folder);
        let second = world(&second_folder);
        let mob = mob(first.clone());
        second
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age = 21;
        {
            let mut navigator = mob
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            first.navigation_change_sequence.store(1, Ordering::Release);
            mob.on_navigation_block_changed(BlockPos::new(4, 64, 0), first.uuid, 1);
            mob.living_entity.entity.set_world(second.clone());
            navigator.move_to_path(Some(route(8)), 1.0, &mob.living_entity)
        };
        mob.process_navigation_updates();
        let index = mob
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_path()
            .map(Path::get_next_node_index);
        first.level.shutdown().await;
        second.level.shutdown().await;
        assert_eq!(index, Some(1));
        Ok(())
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::entity::{
        ai::{goal::Goal, test_support::world},
        mob::slime::SlimeEntity,
        passive::cow::CowEntity,
    };

    struct ControlProbe(Controls, Arc<AtomicBool>);

    #[tokio::test]
    async fn audited_reach_covers_a_route_after_the_mob_grows_up()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::ai::pathfinder::{node::Node, path::Path};

        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        let mob = cow.get_mob_entity();
        let standing = mob
            .audited_reach(cow.as_ref())
            .ok_or("missing adult reach")?;
        let destination = BlockPos::new(8, 64, 0);
        assert!(
            mob.navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .move_to_path(
                    Some(Path::new(vec![Node::new(destination)], destination, true)),
                    1.25,
                    &mob.living_entity,
                )
        );
        cow.get_entity().age.store(-1, Relaxed);
        let baby = mob
            .audited_reach(cow.as_ref())
            .ok_or("missing baby reach")?;
        cow.get_entity().age.store(0, Relaxed);
        let grown = mob
            .audited_reach(cow.as_ref())
            .ok_or("missing grown reach")?;
        assert!(baby.motion.0 > standing.motion.0);
        assert_eq!(grown.motion, baby.motion);
        cow.get_entity().age.store(-1, Relaxed);
        mob.navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_speed(1.0);
        let slower_route = mob
            .audited_reach(cow.as_ref())
            .ok_or("missing slower route reach")?;
        assert_eq!(slower_route.motion, baby.motion);
        cow.get_entity().age.store(0, Relaxed);
        mob.navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_path_mut()
            .ok_or("missing retained path")?
            .advance();
        let done = mob
            .audited_reach(cow.as_ref())
            .ok_or("missing done reach")?;
        assert_eq!(done.motion, standing.motion);
        world.level.shutdown().await;
        Ok(())
    }

    impl Goal for ControlProbe {
        fn can_start(&mut self, _mob: &dyn Mob) -> bool {
            true
        }
        fn tick(&mut self, _mob: &dyn Mob) {
            self.1.store(true, Relaxed);
        }
        fn controls(&self) -> Controls {
            self.0
        }
    }

    fn run_controlled_goals(mob: &dyn Mob) -> [bool; 3] {
        let entity = mob.get_mob_entity();
        entity.clear_ai_goals(mob);
        let ran: [Arc<AtomicBool>; 3] = std::array::from_fn(|_| Arc::new(AtomicBool::new(false)));
        {
            let goals = &entity.goals_selector;
            for (control, observed) in [Controls::MOVE, Controls::LOOK, Controls::JUMP]
                .into_iter()
                .zip(&ran)
            {
                goals.add_goal(0, Box::new(ControlProbe(control, observed.clone())));
            }
        }
        mob.update_control_flags();
        GoalSelector::tick(&entity.goals_selector, mob);
        ran.map(|ran| ran.load(Relaxed))
    }

    #[tokio::test]
    async fn control_flags_use_the_controlling_passenger_and_boat_state()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        let rider = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        cow.get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(rider.clone());
        assert_eq!(run_controlled_goals(&*cow), [false, false, false]);
        let slime = SlimeEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::SLIME,
        ));
        {
            let mut passengers = cow
                .get_entity()
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            passengers.insert(0, slime);
        };
        assert_eq!(run_controlled_goals(&*cow), [true, true, true]);
        cow.get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let boat: Arc<dyn EntityBase> = Arc::new(BoatEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::BOAT,
        )));
        *cow.get_entity()
            .vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&boat));
        let boat_controls = run_controlled_goals(&*cow);
        let chest_boat: Arc<dyn EntityBase> = Arc::new(BoatEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::CHEST_BOAT,
        )));
        *cow.get_entity()
            .vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&chest_boat));
        let chest_boat_controls = run_controlled_goals(&*cow);
        drop((boat, chest_boat));
        world.level.shutdown().await;
        assert_eq!(boat_controls, [true, true, false]);
        assert_eq!(chest_boat_controls, [true, true, false]);
        Ok(())
    }

    #[tokio::test]
    async fn riders_steer_the_mob_they_control() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        let rider = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        cow.get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(rider.clone());
        let cow_entity: Arc<dyn EntityBase> = cow.clone();
        *rider
            .get_entity()
            .vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&cow_entity));
        rider.get_mob_entity().steered().navigator().set_progress(
            crate::entity::ai::pathfinder::NavigatorGoal::new(
                Vector3::new(0.0, 64.0, 0.0),
                Vector3::new(8.0, 64.0, 0.0),
                1.0,
            ),
        );
        let cow_navigating = !cow
            .get_mob_entity()
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_idle();
        let rider_navigating = !rider
            .get_mob_entity()
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_idle();
        cow.get_mob_entity().set_no_ai(true);
        let steers_itself = std::ptr::eq(
            rider.get_mob_entity().steered().mob_entity(),
            rider.get_mob_entity(),
        );
        world.level.shutdown().await;
        assert!(cow_navigating);
        assert!(!rider_navigating);
        assert!(steers_itself);
        Ok(())
    }

    #[tokio::test]
    async fn animal_server_ai_step_clears_love_when_age_is_nonzero()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::ageable::AgeableMob;
        use crate::entity::passive::armadillo::ArmadilloEntity;

        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let armadillo = ArmadilloEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::ARMADILLO,
        ));

        armadillo.mob_entity.set_love_ticks(600, None);
        armadillo
            .mob_entity
            .server_ai_step(armadillo.as_ref(), armadillo.as_ref());
        let adult_in_love = armadillo.mob_entity.is_in_love();

        armadillo.set_age(6000);
        armadillo
            .mob_entity
            .server_ai_step(armadillo.as_ref(), armadillo.as_ref());
        let cooldown_in_love = armadillo.mob_entity.is_in_love();

        armadillo.set_baby(true);
        armadillo.mob_entity.set_love_ticks(600, None);
        armadillo
            .mob_entity
            .server_ai_step(armadillo.as_ref(), armadillo.as_ref());
        let baby_in_love = armadillo.mob_entity.is_in_love();

        world.level.shutdown().await;
        assert!(adult_in_love);
        assert!(!cooldown_in_love);
        assert!(!baby_in_love);
        Ok(())
    }
}
