use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use pumpkin_data::{entity::EntityType, world::WorldEvent};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::vector3::Vector3;

use crate::{
    entity::{
        Entity, EntityBase,
        area_effect_cloud::AreaEffectCloudEntity,
        boss::ender_dragon::EnderDragonPart,
        living::LivingEntity,
        projectile::{
            ProjectileHit, ThrownItemEntity,
            fireball::{AIR_INERTIA, INITIAL_ACCELERATION_POWER, WATER_INERTIA},
            owner::ProjectileOwner,
        },
    },
    server::Server,
};

pub const SPLASH_RANGE: f64 = 4.0;
const SPLASH_RANGE_Y: f64 = 2.0;
const SPLASH_RANGE_SQ: f64 = SPLASH_RANGE * SPLASH_RANGE;

pub struct DragonFireballEntity {
    pub thrown: ThrownItemEntity,
    pub acceleration_power: AtomicU64,
}

impl DragonFireballEntity {
    #[must_use]
    pub fn new(entity: Entity) -> Self {
        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::none(),
            collides_with_projectiles: false,
            has_hit: AtomicBool::new(false),
            gravity: 0.0,
        };
        Self {
            thrown,
            acceleration_power: AtomicU64::new(INITIAL_ACCELERATION_POWER.to_bits()),
        }
    }

    /// Mirrors `new DragonFireball(level, mob, direction)` followed by positioning by the caller.
    #[must_use]
    pub fn new_shot(entity: Entity, shooter: &Entity, direction: Vector3<f64>) -> Self {
        let thrown = ThrownItemEntity::owned(entity, shooter, 0.0);
        let accel = INITIAL_ACCELERATION_POWER;
        let vel = if direction.length_squared() > 0.0 {
            direction.normalize().multiply(accel, accel, accel)
        } else {
            Vector3::default()
        };
        thrown.entity.velocity.store(vel);
        Self {
            thrown,
            acceleration_power: AtomicU64::new(accel.to_bits()),
        }
    }

    #[must_use]
    pub fn get_acceleration_power(&self) -> f64 {
        f64::from_bits(self.acceleration_power.load(Ordering::Relaxed))
    }

    pub fn set_acceleration_power(&self, value: f64) {
        self.acceleration_power
            .store(value.to_bits(), Ordering::Relaxed);
    }

    fn is_owned_entity(&self, other: &dyn EntityBase) -> bool {
        if self.thrown.owner.matches(other.get_entity()) {
            return true;
        }
        if let Some(part) = other.cast_any().downcast_ref::<EnderDragonPart>() {
            return self.thrown.owner.uuid() == Some(part.dragon_uuid);
        }
        false
    }
}

impl EntityBase for DragonFireballEntity {
    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.thrown.owner)
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        self.thrown.owner.write_nbt(nbt);
        nbt.put_double("acceleration_power", self.get_acceleration_power());
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.thrown.owner.read_nbt(nbt);
        if let Some(accel) = nbt
            .get_double("acceleration_power")
            .or_else(|| nbt.get_double("power"))
        {
            self.set_acceleration_power(accel);
        }
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        let entity = self.get_entity();
        let mut velocity = entity.velocity.load();

        let inertia = if entity.touching_water.load(Ordering::Relaxed) {
            WATER_INERTIA
        } else {
            AIR_INERTIA
        };

        let accel = self.get_acceleration_power();
        let speed = velocity.length();
        if speed > 1e-6 {
            let norm = velocity.normalize();
            velocity = norm
                .multiply(accel, accel, accel)
                .add(&velocity)
                .multiply(inertia, inertia, inertia);
            entity.velocity.store(velocity);
        }

        self.thrown.process_tick(caller);
    }

    fn get_entity(&self) -> &Entity {
        self.thrown.get_entity()
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn on_hit(&self, hit: ProjectileHit) {
        if let ProjectileHit::Entity { ref entity, .. } = hit
            && self.is_owned_entity(entity.as_ref())
        {
            return;
        }

        let entity = self.get_entity();
        let world = entity.world.load();
        let fireball_pos = entity.pos.load();
        let search_box =
            entity
                .bounding_box
                .load()
                .expand(SPLASH_RANGE, SPLASH_RANGE_Y, SPLASH_RANGE);

        let mut cloud_pos = fireball_pos;
        for candidate in world.get_all_at_box(&search_box) {
            if candidate.get_living_entity().is_none()
                || !candidate.get_entity().is_alive()
                || candidate.is_spectator()
                || self.is_owned_entity(candidate.as_ref())
            {
                continue;
            }
            let cand_pos = candidate.get_entity().pos.load();
            if fireball_pos.squared_distance_to_vec(&cand_pos) < SPLASH_RANGE_SQ {
                cloud_pos = cand_pos;
                break;
            }
        }

        let owner = self.thrown.owner.get(&world);
        let living_owner = owner
            .as_ref()
            .filter(|o| o.get_living_entity().is_some())
            .map(|o| o.get_entity());

        let cloud_entity = Entity::new(world.clone(), cloud_pos, &EntityType::AREA_EFFECT_CLOUD);
        let cloud = AreaEffectCloudEntity::create_dragon_breath(cloud_entity, living_owner);

        let splash_data = if entity.is_silent() { -1 } else { 1 };
        world.sync_world_event(
            WorldEvent::ParticlesDragonFireballSplash,
            entity.block_pos.load(),
            splash_data,
        );
        world.spawn_entity(cloud);
    }
}
