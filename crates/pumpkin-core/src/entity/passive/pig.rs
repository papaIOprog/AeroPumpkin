use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::Sound;
use pumpkin_data::tag;
use pumpkin_data::{entity::EntityType, item::Item};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::Difficulty;

use crate::entity::EntityBase;
use crate::entity::custom_sound::CustomSound;
use crate::entity::item_steerable::{ItemBasedSteering, ItemSteerable};
use crate::entity::lightning::LightningBoltEntity;
use crate::entity::{
    Entity,
    ageable::AgeableMob,
    ai::goal::{
        breed::BreedGoal, escape_danger::EscapeDangerGoal, follow_parent::FollowParentGoal,
        look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal, swim::SwimGoal,
        tempt::TemptGoal, wander_around::WanderAroundGoal,
    },
    mob::{
        Mob, MobEntity,
        conversion::{ConversionParams, convert_to},
        equipment::RegionalDifficulty,
    },
    passive::animal::Animal,
    player::Player,
};

const PIG_FOOD: &[&Item] = &[
    &Item::CARROT,
    &Item::POTATO,
    &Item::BEETROOT,
    &Item::CARROT_ON_A_STICK,
];

/// Represents a Pig, a common passive mob that provides porkchops.
///
/// Wiki: <https://minecraft.wiki/w/Pig>
pub struct PigEntity {
    pub mob_entity: MobEntity,
    pub ageable_data: crate::entity::ageable::AgeableData,
    pub steering: ItemBasedSteering,
    pub saddled: AtomicBool,
}

impl PigEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let pig = Self {
            mob_entity,
            ageable_data: crate::entity::ageable::AgeableData::default(),
            steering: ItemBasedSteering::new(pumpkin_data::tracked_data::pig::BOOST_TIME),
            saddled: AtomicBool::new(false),
        };
        let mob_arc = Arc::new(pig);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(1, EscapeDangerGoal::new(1.25));
            goal_selector.add_goal(3, BreedGoal::new(1.0));
            goal_selector.add_goal(
                4,
                Box::new(TemptGoal::new(1.2, &[&Item::CARROT_ON_A_STICK], false)),
            );
            goal_selector.add_goal(
                4,
                Box::new(TemptGoal::with_tag(
                    1.2,
                    &tag::Item::MINECRAFT_PIG_FOOD,
                    false,
                )),
            );
            goal_selector.add_goal(5, Box::new(FollowParentGoal::new(1.1)));
            goal_selector.add_goal(6, Box::new(WanderAroundGoal::water_avoiding(1.0)));
            goal_selector.add_goal(
                7,
                LookAtEntityGoal::with_default(mob_weak, &EntityType::PLAYER, 6.0),
            );
            goal_selector.add_goal(8, Box::new(RandomLookAroundGoal::default()));
        };

        mob_arc
    }
}

impl CustomSound for PigEntity {
    fn death_sound(&self) -> Option<Sound> {
        Some(Sound::EntityPigDeath)
    }

    fn hurt_sound(&self) -> Option<Sound> {
        Some(Sound::EntityPigHurt)
    }
}

impl AgeableMob for PigEntity {
    fn get_ageable_data(&self) -> &crate::entity::ageable::AgeableData {
        &self.ageable_data
    }
}

impl Animal for PigEntity {
    fn is_food(&self, item_stack: &ItemStack) -> bool {
        use pumpkin_data::tag::Taggable;
        item_stack
            .item
            .has_tag(&pumpkin_data::tag::Item::MINECRAFT_PIG_FOOD)
            || PIG_FOOD.iter().any(|i| i.id == item_stack.item.id)
    }

    fn get_breed_offspring(&self, _partner: &dyn EntityBase) -> Arc<dyn EntityBase> {
        let entity = self.get_entity();
        Self::new(Entity::new(
            entity.world.load_full(),
            entity.pos.load(),
            &EntityType::PIG,
        ))
    }
}

impl Mob for PigEntity {
    fn can_dispenser_equip_into_slot(&self, slot: &EquipmentSlot) -> bool {
        *slot == EquipmentSlot::SADDLE || self.mob_entity.can_pick_up_loot()
    }

    fn mob_controlling_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        self.saddled_controlling_passenger(Some(&Item::CARROT_ON_A_STICK))
    }

    fn get_ambient_sound(&self) -> Option<Sound> {
        Some(Sound::EntityPigAmbient)
    }

    fn mob_ai_step(&self) {
        if let Some(rider) = self.mob_controlling_passenger()
            && let Some(player) = rider.get_player()
        {
            let entity = player.get_entity();
            let yaw = entity.yaw.load();
            self.get_entity()
                .set_rotation(yaw, entity.pitch.load() * 0.5);
            self.get_entity().body_yaw.store(yaw);
            self.get_entity().head_yaw.store(yaw);
            self.steering.tick_boost();
        }
    }

    fn has_audited_tick(&self) -> bool {
        true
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

    fn mob_init_data_tracker(&self) {
        let entity = self.get_entity();
        let is_baby = self.is_baby();
        if is_baby {
            entity.set_synced_data(pumpkin_data::tracked_data::pig::DATA_BABY_ID, true);
        }
        entity
            .synched_data
            .define(pumpkin_data::tracked_data::pig::BOOST_TIME, VarInt(0));
        entity.set_synced_data(pumpkin_data::tracked_data::pig::SADDLED, self.is_saddled());
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Saddle", self.is_saddled());
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        if let Some(saddle) = nbt.get_byte("Saddle") {
            self.set_saddled(saddle == 1);
        }
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn get_item_steerable(&self) -> Option<&dyn ItemSteerable> {
        Some(self)
    }

    fn is_saddled(&self) -> bool {
        self.saddled.load(Ordering::Relaxed)
    }

    fn can_be_saddled(&self) -> bool {
        self.mob_entity.living_entity.entity.is_alive() && !self.is_baby()
    }

    fn set_saddled(&self, saddled: bool) {
        self.saddled.store(saddled, Ordering::Relaxed);
        self.get_entity()
            .set_synced_data(pumpkin_data::tracked_data::pig::SADDLED, saddled);
    }

    fn mob_on_lightning_strike(&self, caller: &dyn EntityBase, lightning: &LightningBoltEntity) {
        let world = self.get_entity().world.load_full();
        let converted = (world.level_info.load().difficulty != Difficulty::Peaceful)
            .then(|| {
                convert_to(
                    self,
                    &EntityType::ZOMBIFIED_PIGLIN,
                    ConversionParams::single(false, true),
                    |zp| {
                        let difficulty =
                            RegionalDifficulty::at(&world, self.get_entity().pos.load());
                        zp.populate_default_equipment_slots(&world, &difficulty);
                        zp.get_mob_entity()
                            .persistence_required
                            .store(true, Ordering::Relaxed);
                    },
                )
            })
            .flatten();
        if converted.is_none() {
            self.mob_entity
                .living_entity
                .on_lightning_strike(caller, lightning);
        }
    }

    fn mob_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        if item_stack.get_item() == &pumpkin_data::item::Item::SADDLE
            && self.can_be_saddled()
            && !self.is_saddled()
        {
            self.set_saddled(true);
            item_stack.decrement_unless_creative(player.gamemode.load(), 1);
            let entity = self.get_entity();
            let world = entity.world.load();
            let pos = entity.pos.load();
            world.play_sound(
                Sound::EntityPigSaddle,
                pumpkin_data::sound::SoundCategory::Neutral,
                &pos,
            );
            return true;
        }

        if self.is_saddled() && !self.get_entity().has_passengers() && !self.is_food(item_stack) {
            let world = player.world();
            if player.get_entity().can_ride()
                && let Some(vehicle) = world.get_entity_by_id(self.get_entity().entity_id)
                && let Some(passenger) = world.get_player_by_id(player.entity_id())
            {
                self.get_entity()
                    .add_passenger(vehicle, passenger as Arc<dyn EntityBase>);
                return true;
            }
        }
        self.animal_interact(player, item_stack)
    }
}

impl ItemSteerable for PigEntity {
    fn boost(&self) -> bool {
        let mut rng = self.get_random();
        self.steering.boost(self.get_entity(), &mut rng)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
