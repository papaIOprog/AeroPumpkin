use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, AtomicI32, Ordering},
};

use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{entity::EntityType, item::Item};
use pumpkin_nbt::compound::NbtCompound;
use rand::RngExt;

use crate::entity::ai::pathfinder::node::PathType;
use crate::entity::custom_sound::CustomSound;
use crate::entity::{
    Entity, EntityBase,
    ageable::AgeableMob,
    ai::goal::{
        breed::BreedGoal, escape_danger::EscapeDangerGoal, follow_parent::FollowParentGoal,
        look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal, swim::SwimGoal,
        tempt::TemptGoal, wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
    passive::animal::Animal,
    player::Player,
};
use crate::plugin::api::events::entity::entity_drop_item::EntityDropItemEvent;

const EGG_LAY_TIME: std::ops::Range<i32> = 6000..12000;
const CHICKEN_JOCKEY_EXPERIENCE_REWARD: u32 = 10;

/// Represents a Chicken, a passive mob that lays eggs and is immune to fall damage.
///
/// Wiki: <https://minecraft.wiki/w/Chicken>
pub struct ChickenEntity {
    pub mob_entity: MobEntity,
    egg_lay_time: AtomicI32,
    is_chicken_jockey: AtomicBool,
    pub ageable_data: crate::entity::ageable::AgeableData,
}

impl ChickenEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let egg_lay_time = rand::rng().random_range(EGG_LAY_TIME);
        let chicken = Self {
            mob_entity,
            egg_lay_time: AtomicI32::new(egg_lay_time),
            is_chicken_jockey: AtomicBool::new(false),
            ageable_data: crate::entity::ageable::AgeableData::default(),
        };
        let mob_arc = Arc::new(chicken);
        mob_arc
            .mob_entity
            .navigator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_pathfinding_malus(PathType::Water, 0.0);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(1, EscapeDangerGoal::new(1.4));
            goal_selector.add_goal(2, BreedGoal::new(1.0));
            goal_selector.add_goal(
                3,
                Box::new(TemptGoal::with_tag(
                    1.0,
                    &pumpkin_data::tag::Item::MINECRAFT_CHICKEN_FOOD,
                    false,
                )),
            );
            goal_selector.add_goal(4, Box::new(FollowParentGoal::new(1.1)));
            goal_selector.add_goal(5, Box::new(WanderAroundGoal::water_avoiding(1.0)));
            goal_selector.add_goal(
                6,
                LookAtEntityGoal::with_default(mob_weak, &EntityType::PLAYER, 6.0),
            );
            goal_selector.add_goal(7, Box::new(RandomLookAroundGoal::default()));
        };

        mob_arc
    }

    fn lay_egg(&self) -> bool {
        let entity = self.get_entity();
        let mut drop_event =
            EntityDropItemEvent::new(entity.entity_id, "minecraft:egg".to_string(), 1);
        if let Some(server) = entity.world.load().server.upgrade() {
            server
                .plugin_manager
                .fire_blocking(&server, &mut drop_event);
        }
        if drop_event.cancelled {
            return false;
        }
        entity.spawn_at_location(ItemStack::new(1, &Item::EGG));
        true
    }

    pub fn is_chicken_jockey(&self) -> bool {
        self.is_chicken_jockey.load(Ordering::Relaxed)
    }

    pub fn set_chicken_jockey(&self, is_chicken_jockey: bool) {
        self.is_chicken_jockey
            .store(is_chicken_jockey, Ordering::Relaxed);
    }
}

impl CustomSound for ChickenEntity {
    fn death_sound(&self) -> Option<Sound> {
        Some(Sound::EntityChickenDeath)
    }

    fn hurt_sound(&self) -> Option<Sound> {
        Some(Sound::EntityChickenHurt)
    }

    fn sound_category(&self) -> SoundCategory {
        SoundCategory::Neutral
    }
}

impl AgeableMob for ChickenEntity {
    fn get_ageable_data(&self) -> &crate::entity::ageable::AgeableData {
        &self.ageable_data
    }
}

impl Animal for ChickenEntity {
    fn is_food(&self, item_stack: &ItemStack) -> bool {
        use pumpkin_data::tag::Taggable;
        item_stack
            .item
            .has_tag(&pumpkin_data::tag::Item::MINECRAFT_CHICKEN_FOOD)
    }
}

impl Mob for ChickenEntity {
    fn get_ambient_sound(&self) -> Option<Sound> {
        Some(Sound::EntityChickenAmbient)
    }

    fn mob_on_rider_positioned(&self, passenger: &dyn EntityBase) {
        if passenger.get_living_entity().is_some() {
            passenger
                .get_entity()
                .body_yaw
                .store(self.get_entity().body_yaw.load());
        }
    }

    fn has_audited_tick(&self) -> bool {
        true
    }

    fn audited_spawn_distance(&self) -> f64 {
        // The egg drops anywhere in its block.
        if self.egg_lay_time.load(Ordering::Relaxed) <= 1 {
            1.0
        } else {
            0.0
        }
    }

    fn as_ageable(&self) -> Option<&dyn AgeableMob> {
        Some(self)
    }

    fn as_custom_sound(&self) -> Option<&dyn CustomSound> {
        Some(self)
    }

    fn as_animal(&self) -> Option<&dyn Animal> {
        Some(self)
    }

    fn remove_when_far_away(&self, _distance_sq: f64) -> bool {
        self.is_chicken_jockey()
    }

    fn get_base_experience_reward(&self) -> u32 {
        if self.is_chicken_jockey() {
            CHICKEN_JOCKEY_EXPERIENCE_REWARD
        } else {
            self.get_entity().entity_type.experience_reward
        }
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("IsChickenJockey", self.is_chicken_jockey());
        nbt.put_int("EggLayTime", self.egg_lay_time.load(Ordering::Relaxed));
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.set_chicken_jockey(nbt.get_bool("IsChickenJockey").unwrap_or(false));
        if let Some(egg_lay_time) = nbt.get_int("EggLayTime") {
            self.egg_lay_time.store(egg_lay_time, Ordering::Relaxed);
        }
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn mob_init_data_tracker(&self) {
        let entity = self.get_entity();
        let is_baby = entity.age.load(Ordering::Relaxed) < 0;
        if is_baby {
            entity.set_synced_data(pumpkin_data::tracked_data::chicken::BABY_ID, true);
        }
    }

    fn mob_ai_step(&self) {
        let living = &self.mob_entity.living_entity;
        let entity = &living.entity;
        let velocity = entity.velocity.load();
        if !entity.on_ground.load(Ordering::Relaxed) && velocity.y < 0.0 {
            entity.set_velocity(velocity.multiply(1.0, 0.6, 1.0));
        }
        if entity.is_alive()
            && !living.is_dead_or_dying()
            && !self.is_baby()
            && !self.is_chicken_jockey()
            && self.egg_lay_time.fetch_sub(1, Ordering::Relaxed) <= 1
        {
            let mut rng = self.get_random();
            if self.lay_egg() {
                self.play_entity_sound(
                    Sound::EntityChickenEgg,
                    1.0,
                    (rng.random::<f32>() - rng.random::<f32>()).mul_add(0.2, 1.0),
                );
                entity
                    .world
                    .load()
                    .emit_game_event(GameEvent::EntityPlace.name(), entity.pos.load());
            }
            self.egg_lay_time
                .store(rng.random_range(EGG_LAY_TIME), Ordering::Relaxed);
        }
    }

    fn mob_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        self.animal_interact(player, item_stack)
    }
}
