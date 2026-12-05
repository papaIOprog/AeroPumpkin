use pumpkin_data::effect::StatusEffect;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::Sound;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::{
    Entity,
    mob::{Mob, MobEntity, skeleton::SkeletonEntityBase, spawn::SpawnGroupData},
    projectile::arrow::ArrowEntity,
};
use crate::world::World;

pub struct BoggedSkeletonEntity {
    entity: Arc<SkeletonEntityBase>,
}

impl BoggedSkeletonEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let entity = SkeletonEntityBase::with_increased_attack_interval(entity);
        let bogged = Self { entity };
        Arc::new(bogged)
    }
}

impl Mob for BoggedSkeletonEntity {
    fn get_ambient_sound(&self) -> Option<Sound> {
        Some(Sound::EntityBoggedAmbient)
    }

    fn mob_ride_tick(&self) {
        crate::entity::mob::copy_steered_vehicle_body_yaw(self);
    }

    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        super::finalize_skeleton_spawn(self, world, group_data)
    }

    fn get_walk_target_value(&self, pos: &BlockPos) -> f32 {
        crate::entity::mob::monster_walk_target_value(self, pos)
    }

    fn can_use_non_melee_weapon(&self, stack: &ItemStack) -> bool {
        super::can_use_non_melee_weapon(stack)
    }

    fn get_preferred_weapon_type(&self) -> Option<&'static pumpkin_data::tag::Tag> {
        Some(&super::SKELETON_PREFERRED_WEAPONS)
    }

    fn get_arrow(&self, arrow: ArrowEntity) -> ArrowEntity {
        // Vanilla `Bogged.getArrow`.
        super::arrow_with_effect(arrow, &StatusEffect::POISON, 100)
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.entity.mob_entity
    }
}
