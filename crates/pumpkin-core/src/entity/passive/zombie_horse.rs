use std::sync::{Arc, atomic::Ordering};

use pumpkin_data::attributes::Attributes;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::Sound;
use pumpkin_nbt::compound::NbtCompound;
use rand::RngExt;

use crate::entity::{
    Entity, EntityBase,
    ageable::AgeableData,
    ai::goal::swim::SwimGoal,
    mob::{Mob, MobEntity, spawn::SpawnGroupData},
    passive::abstract_horse::{
        AbstractHorse, AbstractHorseData, register_horse_goals,
    },
    passive::animal::Animal,
    player::Player,
};
use crate::world::World;

const ZOMBIE_HORSE_JUMP_STEP: f64 = 0.066_666_666_666_666_67;

pub struct ZombieHorseEntity {
    pub mob_entity: MobEntity,
    pub ageable_data: AgeableData,
    horse_data: AbstractHorseData,
}

impl ZombieHorseEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let horse = Self {
            mob_entity,
            ageable_data: AgeableData::default(),
            horse_data: AbstractHorseData::default(),
        };
        let mob_arc = Arc::new(horse);
        let mob: Arc<dyn Mob> = mob_arc.clone();
        register_horse_goals(&mob);
        let goals = &mob_arc.mob_entity.goals_selector;
        goals.add_goal(0, Box::new(SwimGoal::default()));

        mob_arc
    }
}

fn generate_zombie_horse_jump_strength(mut probability: impl FnMut() -> f64) -> f64 {
    0.5 + probability() * ZOMBIE_HORSE_JUMP_STEP
        + probability() * ZOMBIE_HORSE_JUMP_STEP
        + probability() * ZOMBIE_HORSE_JUMP_STEP
}

fn generate_zombie_horse_speed(mut probability: impl FnMut() -> f64) -> f64 {
    (9.0 + probability() + probability() + probability()) / f64::from(42.16f32)
}

crate::impl_abstract_horse!(
    ZombieHorseEntity,
    {
        fn is_mob_controlled(&self) -> bool {
            self.mob_entity
                .first_passenger()
                .is_some_and(|passenger| passenger.get_mob().is_some())
        }

        fn finalize_horse_spawn(
            &self,
            _world: &Arc<World>,
            group_data: Option<SpawnGroupData>,
        ) -> Option<SpawnGroupData> {
            self.randomize_attributes();
            self.finalize_spawn_super(group_data)
        }

        fn randomize_attributes(&self) {
            let mut rng = self.get_random();
            let living = &self.mob_entity.living_entity;
            living.set_attribute_base(
                &Attributes::GENERIC_JUMP_STRENGTH,
                generate_zombie_horse_jump_strength(|| rng.random()),
            );
            living.set_attribute_base(
                &Attributes::GENERIC_MOVEMENT_SPEED,
                generate_zombie_horse_speed(|| rng.random()),
            );
        }

        fn get_angry_sound(&self) -> Option<Sound> {
            Some(Sound::EntityHorseAngry)
        }

        fn get_eating_sound(&self) -> Option<Sound> {
            Some(Sound::EntityHorseEat)
        }
    },
    {
        fn can_age_up(&self) -> bool {
            false
        }
    }
);

impl Animal for ZombieHorseEntity {
    fn is_food(&self, _item_stack: &ItemStack) -> bool {
        false
    }

    fn can_mate(&self, _partner: &dyn EntityBase) -> bool {
        false
    }
}

impl Mob for ZombieHorseEntity {
    crate::abstract_horse_mob_hooks!();

    fn sun_protection_slot(&self) -> EquipmentSlot {
        EquipmentSlot::BODY
    }

    fn can_be_leashed(&self) -> bool {
        self.is_tamed() || !self.is_mob_controlled()
    }

    fn remove_when_far_away(&self, _distance_sq: f64) -> bool {
        true
    }

    fn mob_interact_with_hand(
        &self,
        _player: &Arc<Player>,
        _item_stack: &mut ItemStack,
        _hand: pumpkin_util::Hand,
    ) -> Option<bool> {
        self.mob_entity
            .persistence_required
            .store(true, Ordering::Relaxed);
        None
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_horse_nbt(nbt);
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.read_horse_nbt(nbt);
    }

    fn mob_init_data_tracker(&self) {
        self.init_horse_data_tracker();
    }

    fn mob_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        if let Some(result) = self.handle_important_interactions(player, item_stack) {
            return result;
        }
        if let Some(result) = self.interact_with_held_item(player, item_stack, false) {
            return result;
        }
        self.horse_mob_interact(player, item_stack, Sound::EntityZombieHorseAmbient)
    }
}
