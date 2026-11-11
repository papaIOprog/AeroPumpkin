use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Effect;
use pumpkin_data::world::WorldEvent;
use std::sync::Arc;

use crate::entity::mob::equipment::RegionalDifficulty;
use crate::entity::mob::zombie::ZombieEntityBase;
use crate::entity::{
    Entity, EntityBase,
    mob::{Mob, MobEntity, spawn::SpawnGroupData},
};
use crate::world::World;
use pumpkin_data::entity::EntityType;
use pumpkin_nbt::compound::NbtCompound;
use rand::RngExt;

pub struct HuskEntity {
    entity: Arc<ZombieEntityBase>,
}

impl HuskEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let entity = ZombieEntityBase::new(entity);
        let zombie = Self { entity };
        Arc::new(zombie)
    }
}

const HUNGER_TICKS_PER_DIFFICULTY: i32 = 140;

impl Mob for HuskEntity {
    crate::zombie_mob_hooks!(entity);

    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        let group_data = self.entity.finalize_zombie_spawn(self, world, group_data);
        let mut rng = self.get_random();
        let difficulty_modifier =
            RegionalDifficulty::at(world, self.get_entity().pos.load()).special_multiplier;
        self.get_mob_entity().set_can_pick_up_loot(
            rng.random::<f32>() < MobEntity::MAX_PICKUP_LOOT_CHANCE * difficulty_modifier,
        );
        group_data
    }

    fn wants_to_pick_up(&self, stack: &ItemStack) -> bool {
        super::wants_to_pick_up(self, stack)
    }

    fn do_hurt_target(&self, target: &dyn EntityBase) -> bool {
        if !self.entity.do_hurt_target(self, target) {
            return false;
        }
        let main_hand_empty = self
            .get_mob_entity()
            .living_entity
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&EquipmentSlot::MAIN_HAND)
            .is_empty();
        if main_hand_empty && let Some(living) = target.get_living_entity() {
            let world = self.get_entity().world.load_full();
            let difficulty =
                RegionalDifficulty::at(&world, self.get_entity().pos.load()).effective_difficulty;
            living.add_effect(Effect {
                effect_type: &StatusEffect::HUNGER,
                duration: HUNGER_TICKS_PER_DIFFICULTY * difficulty as i32,
                amplifier: 0,
                ambient: false,
                show_particles: true,
                show_icon: true,
                blend: false,
            });
        }
        true
    }

    fn post_tick(&self) {
        self.entity
            .tick_drowning(self, &EntityType::ZOMBIE, WorldEvent::SoundHuskToZombie);
    }

    fn populate_default_equipment_slots(
        &self,
        world: &Arc<World>,
        difficulty: &RegionalDifficulty,
    ) {
        self.entity
            .populate_default_equipment_slots(world, difficulty);
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.entity.write_nbt(nbt);
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.entity.read_nbt(self, nbt);
    }
}
