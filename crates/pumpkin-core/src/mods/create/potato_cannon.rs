//! Create's potato cannon: the handheld launcher (`create:potato_cannon`),
//! its projectile entity (`create:potato_projectile`), and its built-in ammo
//! table (`PotatoCannonProjectileType`).
//!
//! Ported from `com.simibubi.create.content.equipment.potatoCannon` (Create
//! 6.0.10, MIT licensed).

use std::any::Any;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::damage::DamageType;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::GameMode;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::version::JavaMinecraftVersion;
use rand::RngExt;

use crate::entity::living::LivingEntity;
use crate::entity::projectile::owner::ProjectileOwner;
use crate::entity::projectile::{ProjectileHit, ThrownItemEntity};
use crate::entity::{Entity, EntityBase};
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::equipment;
use crate::server::Server;
use crate::world::World;

/// Create's `AllEntityTypes.POTATO_PROJECTILE`.
pub const POTATO_PROJECTILE: &str = "create:potato_projectile";
/// Create's `AllItems.POTATO_CANNON`.
pub const POTATO_CANNON: &str = "create:potato_cannon";

/// Base gravity per tick before `gravity_multiplier` (`PotatoProjectileEntity.tick`).
const BASE_GRAVITY: f64 = 0.05;
/// Base launch speed for the handheld cannon (`PotatoCannonItem.use`).
const HANDHELD_BASE_SPEED: f64 = 1.45;
/// Maximum lifetime in ticks before despawning without a hit.
const MAX_AGE_TICKS: i32 = 600;

/// Special hit effect for specific built-in potato cannon ammo types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmmoHitEffect {
    None,
    /// `baked_potato`: sets the target on fire for 3 seconds.
    SetOnFire(i32),
    /// `poisonous_potato`: applies Poison for 4 seconds.
    Poison,
    /// `glow_berries`: applies Glowing for 10 seconds.
    Glow,
    /// `golden_apple` / `enchanted_golden_apple`: applies Regeneration.
    Regenerate { duration: i32, amplifier: u8 },
    /// `chorus_fruit`: teleports the hit entity randomly nearby.
    ChorusTeleport,
}

/// Create's `PotatoCannonProjectileType` properties for one ammo item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PotatoAmmo {
    pub damage: f32,
    pub reload_ticks: i32,
    pub velocity_multiplier: f32,
    pub knockback: f32,
    pub gravity_multiplier: f32,
    pub sound_pitch: f32,
    pub split: u8,
    pub sticky: bool,
    pub on_hit: AmmoHitEffect,
}

impl PotatoAmmo {
    const fn basic(
        damage: f32,
        reload_ticks: i32,
        velocity_multiplier: f32,
        knockback: f32,
        sound_pitch: f32,
    ) -> Self {
        Self {
            damage,
            reload_ticks,
            velocity_multiplier,
            knockback,
            gravity_multiplier: 1.0,
            sound_pitch,
            split: 1,
            sticky: false,
            on_hit: AmmoHitEffect::None,
        }
    }
}

/// Built-in `PotatoCannonProjectileType` lookup matching Create 6.0.10's
/// `data/create/create/potato_projectile/type/*.json` registry.
#[must_use]
pub fn ammo_for_item(item: &Item) -> Option<PotatoAmmo> {
    let key = item
        .registry_key
        .strip_prefix("minecraft:")
        .unwrap_or(item.registry_key);
    Some(match key {
        "potato" => PotatoAmmo::basic(5.0, 15, 1.25, 1.5, 1.25),
        "baked_potato" => PotatoAmmo {
            on_hit: AmmoHitEffect::SetOnFire(3),
            ..PotatoAmmo::basic(5.0, 15, 1.25, 1.5, 1.1)
        },
        "poisonous_potato" => PotatoAmmo {
            on_hit: AmmoHitEffect::Poison,
            ..PotatoAmmo::basic(5.0, 15, 1.25, 1.5, 1.25)
        },
        "carrot" => PotatoAmmo::basic(4.0, 12, 1.45, 0.3, 1.5),
        "golden_carrot" => PotatoAmmo::basic(12.0, 15, 1.45, 0.5, 1.5),
        "beetroot" => PotatoAmmo::basic(2.0, 5, 1.6, 0.1, 1.6),
        "apple" => PotatoAmmo::basic(5.0, 10, 1.45, 0.5, 1.1),
        "golden_apple" => PotatoAmmo {
            on_hit: AmmoHitEffect::Regenerate {
                duration: 100,
                amplifier: 1,
            },
            ..PotatoAmmo::basic(8.0, 10, 1.45, 0.5, 1.0)
        },
        "enchanted_golden_apple" => PotatoAmmo {
            on_hit: AmmoHitEffect::Regenerate {
                duration: 400,
                amplifier: 1,
            },
            ..PotatoAmmo::basic(12.0, 10, 1.45, 0.5, 1.0)
        },
        "sweet_berries" => PotatoAmmo {
            split: 3,
            ..PotatoAmmo::basic(2.0, 10, 1.05, 0.1, 1.25)
        },
        "glow_berries" => PotatoAmmo {
            split: 3,
            on_hit: AmmoHitEffect::Glow,
            ..PotatoAmmo::basic(2.0, 10, 1.05, 0.1, 1.25)
        },
        "melon_slice" => PotatoAmmo::basic(3.0, 8, 1.45, 0.1, 1.5),
        "glistering_melon_slice" => PotatoAmmo::basic(5.0, 8, 1.45, 0.5, 1.5),
        "chorus_fruit" => PotatoAmmo {
            on_hit: AmmoHitEffect::ChorusTeleport,
            ..PotatoAmmo::basic(3.0, 15, 1.2, 0.05, 1.0)
        },
        "pumpkin_pie" => PotatoAmmo {
            sticky: true,
            ..PotatoAmmo::basic(7.0, 15, 1.1, 0.05, 1.1)
        },
        "cake" => PotatoAmmo {
            sticky: true,
            ..PotatoAmmo::basic(8.0, 15, 1.1, 0.1, 1.0)
        },
        "create:chocolate_glazed_berries" => PotatoAmmo {
            split: 3,
            ..PotatoAmmo::basic(4.0, 10, 1.05, 0.1, 1.25)
        },
        "create:honeyed_apple" => PotatoAmmo {
            sticky: true,
            ..PotatoAmmo::basic(6.0, 10, 1.35, 0.5, 1.1)
        },
        "create:sweet_roll" => PotatoAmmo {
            sticky: true,
            ..PotatoAmmo::basic(6.0, 15, 1.1, 0.1, 1.0)
        },
        _ => return None,
    })
}

/// Whether `item` is valid potato cannon ammunition.
#[must_use]
pub fn is_ammo(item: &Item) -> bool {
    ammo_for_item(item).is_some()
}

/// Create's `PotatoProjectileEntity`.
pub struct PotatoProjectileEntity {
    pub thrown: ThrownItemEntity,
    stack: Mutex<ItemStack>,
    ammo: Mutex<PotatoAmmo>,
    recovery_chance: f32,
    age: AtomicI32,
}

impl PotatoProjectileEntity {
    /// Spawns a potato projectile in `world` at `origin` with `velocity`.
    pub fn spawn(
        world: &Arc<World>,
        origin: Vector3<f64>,
        velocity: Vector3<f64>,
        owner: Option<&Entity>,
        stack: ItemStack,
        ammo: PotatoAmmo,
        recovery_chance: f32,
    ) -> Option<Arc<Self>> {
        let entity_type = EntityType::from_name(POTATO_PROJECTILE)?;
        let entity = Entity::new(Arc::clone(world), origin, entity_type);
        let gravity = BASE_GRAVITY * f64::from(ammo.gravity_multiplier);
        let thrown = if let Some(shooter) = owner {
            ThrownItemEntity::owned(entity, shooter, gravity)
        } else {
            ThrownItemEntity {
                entity,
                owner: ProjectileOwner::none(),
                collides_with_projectiles: false,
                has_hit: AtomicBool::new(false),
                gravity,
            }
        };
        thrown.entity.velocity.store(velocity);
        let horiz = velocity.horizontal_length();
        thrown.entity.set_rotation(
            velocity.x.atan2(velocity.z) as f32 * 57.295_776,
            velocity.y.atan2(horiz) as f32 * 57.295_776,
        );
        let projectile = Arc::new(Self {
            thrown,
            stack: Mutex::new(stack),
            ammo: Mutex::new(ammo),
            recovery_chance,
            age: AtomicI32::new(0),
        });
        world.spawn_entity(projectile.clone());
        Some(projectile)
    }

    /// Reconstructs a `PotatoProjectileEntity` from a saved entity (`EntityType.create`).
    pub(crate) fn from_entity(entity: Entity) -> Arc<Self> {
        let default_ammo = ammo_for_item(&Item::POTATO).unwrap_or(PotatoAmmo::basic(
            5.0, 15, 1.25, 1.5, 1.25,
        ));
        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::none(),
            collides_with_projectiles: false,
            has_hit: AtomicBool::new(false),
            gravity: BASE_GRAVITY * f64::from(default_ammo.gravity_multiplier),
        };
        Arc::new(Self {
            thrown,
            stack: Mutex::new(ItemStack::new(1, &Item::POTATO)),
            ammo: Mutex::new(default_ammo),
            recovery_chance: 0.0,
            age: AtomicI32::new(0),
        })
    }

    fn apply_hit_effect(effect: AmmoHitEffect, target: &Arc<dyn EntityBase>) {
        let entity = target.get_entity();
        match effect {
            AmmoHitEffect::None => {}
            AmmoHitEffect::SetOnFire(seconds) => {
                entity.set_on_fire_for(seconds as f32);
            }
            AmmoHitEffect::Poison => {
                if let Some(living) = target.get_living_entity() {
                    living.add_effect(Effect {
                        effect_type: &StatusEffect::POISON,
                        duration: 80,
                        amplifier: 0,
                        ambient: false,
                        show_particles: true,
                        show_icon: true,
                        blend: false,
                    });
                }
            }
            AmmoHitEffect::Glow => {
                if let Some(living) = target.get_living_entity() {
                    living.add_effect(Effect {
                        effect_type: &StatusEffect::GLOWING,
                        duration: 200,
                        amplifier: 0,
                        ambient: false,
                        show_particles: true,
                        show_icon: true,
                        blend: false,
                    });
                }
            }
            AmmoHitEffect::Regenerate {
                duration,
                amplifier,
            } => {
                if let Some(living) = target.get_living_entity() {
                    living.add_effect(Effect {
                        effect_type: &StatusEffect::REGENERATION,
                        duration,
                        amplifier,
                        ambient: false,
                        show_particles: true,
                        show_icon: true,
                        blend: false,
                    });
                }
            }
            AmmoHitEffect::ChorusTeleport => {
                let mut rng = rand::rng();
                let base = entity.pos.load();
                let dx = rng.random_range(-8.0..=8.0);
                let dz = rng.random_range(-8.0..=8.0);
                entity.set_pos(Vector3::new(base.x + dx, base.y, base.z + dz));
            }
        }
    }

    fn play_pop_sound(&self, world: &World, sticky: bool, pitch: f32) {
        let pos = self.thrown.entity.pos.load();
        let sound = if sticky {
            Sound::BlockSlimeBlockBreak
        } else {
            Sound::EntityItemPickup
        };
        world.play_sound_fine(sound, SoundCategory::Players, &pos, 0.75, pitch);
    }

    fn maybe_recover_item(&self, world: &Arc<World>) {
        if self.recovery_chance <= 0.0 || rand::random::<f32>() >= self.recovery_chance {
            return;
        }
        let stack = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !stack.is_empty() {
            world.drop_stack(&self.thrown.entity.block_pos.load(), stack);
        }
    }
}

impl EntityBase for PotatoProjectileEntity {
    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.thrown.owner)
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        let age = self.age.fetch_add(1, Ordering::Relaxed) + 1;
        if age > MAX_AGE_TICKS {
            self.thrown.entity.remove();
            return;
        }
        self.thrown.process_tick(caller);
    }

    fn get_entity(&self) -> &Entity {
        &self.thrown.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn Any {
        self
    }

    fn on_hit(&self, hit: ProjectileHit) {
        let world = self.thrown.entity.world.load();
        let ammo = *self
            .ammo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match hit {
            ProjectileHit::Entity { ref entity, .. } => {
                let owner = self.thrown.owner.get(&world);
                let dealt = entity.damage_with_context(
                    entity.as_ref(),
                    ammo.damage,
                    DamageType::THROWN,
                    None,
                    Some(self),
                    owner.as_deref(),
                );
                if dealt {
                    if ammo.knockback > 0.0 {
                        let vel = self.thrown.entity.velocity.load();
                        let horiz = Vector3::new(vel.x, 0.0, vel.z);
                        let len = horiz.length();
                        if len > 1.0e-5 {
                            let scale = f64::from(ammo.knockback) * 0.6 / len;
                            let target_ent = entity.get_entity();
                            let prev = target_ent.velocity.load();
                            target_ent.set_velocity(Vector3::new(
                                prev.x + horiz.x * scale,
                                prev.y + 0.1,
                                prev.z + horiz.z * scale,
                            ));
                        }
                    }
                    Self::apply_hit_effect(ammo.on_hit, entity);
                }
                self.play_pop_sound(&world, ammo.sticky, ammo.sound_pitch);
                self.maybe_recover_item(&world);
            }
            ProjectileHit::Block { .. } => {
                self.play_pop_sound(&world, ammo.sticky, ammo.sound_pitch);
                self.maybe_recover_item(&world);
            }
        }
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        let stack = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !stack.is_empty() {
            let mut item_nbt = NbtCompound::new();
            stack.write_item_stack(&mut item_nbt);
            nbt.put_compound("Item", item_nbt);
        }
        nbt.put_float("Recovery", self.recovery_chance);
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        if let Some(item_nbt) = nbt.get_compound("Item")
            && let Some(stack) = ItemStack::read_item_stack(item_nbt)
        {
            if let Some(ammo) = ammo_for_item(stack.item) {
                *self
                    .ammo
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = ammo;
            }
            *self
                .stack
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = stack;
        }
    }

    /// `PotatoProjectileEntity.writeSpawnData(RegistryFriendlyByteBuf)`:
    /// `ItemStack.OPTIONAL_STREAM_CODEC`, 3 velocity floats, `recoveryChance`.
    fn neoforge_spawn_data(&self) -> Option<Vec<u8>> {
        let stack = self
            .stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let velocity = self.thrown.entity.velocity.load();
        let mut payload = Vec::new();
        ItemStackSerializer(Cow::Borrowed(&stack))
            .write_with_version(&mut payload, &JavaMinecraftVersion::V_1_21)
            .ok()?;
        payload.write_f32_be(velocity.x as f32).ok()?;
        payload.write_f32_be(velocity.y as f32).ok()?;
        payload.write_f32_be(velocity.z as f32).ok()?;
        payload.write_f32_be(self.recovery_chance).ok()?;

        let mut data = Vec::with_capacity(payload.len() + 10);
        data.write_var_int(&VarInt(self.thrown.entity.entity_id))
            .ok()?;
        data.write_var_int(&VarInt(payload.len() as i32)).ok()?;
        data.extend_from_slice(&payload);
        Some(data)
    }

    fn send_bedrock_spawn_packet(&self, _client: &crate::net::bedrock::BedrockClient) {}
}

/// Fires a volley (`ammo.split` projectiles) from `origin` along unit vector `direction`.
pub fn fire_volley(
    world: &Arc<World>,
    origin: Vector3<f64>,
    direction: Vector3<f64>,
    base_velocity: Vector3<f64>,
    speed: f64,
    owner: Option<&Entity>,
    ammo_item: &'static Item,
    ammo: PotatoAmmo,
    recovery_chance: f32,
) -> usize {
    let dir = direction.normalize();
    let count = ammo.split.max(1);
    let spread = if count > 1 { 0.08 } else { 0.015 };
    let mut rng = rand::rng();
    let mut spawned = 0;
    for _ in 0..count {
        let jitter = Vector3::new(
            rng.random_range(-spread..=spread),
            rng.random_range(-spread..=spread),
            rng.random_range(-spread..=spread),
        );
        let velocity = (dir + jitter).normalize() * speed + base_velocity;
        if PotatoProjectileEntity::spawn(
            world,
            origin,
            velocity,
            owner,
            ItemStack::new(1, ammo_item),
            ammo,
            recovery_chance,
        )
        .is_some()
        {
            spawned += 1;
        }
    }
    world.play_sound_fine(
        Sound::EntityFireworkRocketLaunch,
        SoundCategory::Players,
        &origin,
        0.55,
        ammo.sound_pitch,
    );
    spawned
}

/// Create's handheld `PotatoCannonItem` (`create:potato_cannon`).
pub struct PotatoCannonItem;

impl ItemMetadata for PotatoCannonItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[POTATO_CANNON])
    }
}

impl PotatoCannonItem {
    /// Finds the first valid ammo stack in `player`'s offhand or main inventory
    /// and optionally consumes 1 item from it.
    fn take_ammo(player: &crate::entity::player::Player, consume: bool) -> Option<(&'static Item, PotatoAmmo)> {
        let offhand = player.inventory.off_hand_item();
        if !offhand.is_empty()
            && let Some(ammo) = ammo_for_item(offhand.item)
        {
            let item = offhand.item;
            if consume {
                let mut updated = offhand;
                updated.decrement(1);
                player
                    .inventory
                    .set_stack_in_hand(pumpkin_util::Hand::Left, updated);
            }
            return Some((item, ammo));
        }

        let main_len = player
            .inventory
            .main_inventory
            .read()
            .map(|inv| inv.len())
            .unwrap_or(0);
        for slot in 0..main_len {
            let stack = player.inventory.get_stack(slot);
            if !stack.is_empty()
                && let Some(ammo) = ammo_for_item(stack.item)
            {
                let item = stack.item;
                if consume {
                    let mut updated = stack;
                    updated.decrement(1);
                    player.inventory.set_stack(slot, updated);
                }
                return Some((item, ammo));
            }
        }
        None
    }
}

impl ItemBehaviour for PotatoCannonItem {
    fn normal_use(&self, _item: &Item, player: &crate::entity::player::Player) {
        if player.has_item_cooldown(POTATO_CANNON) {
            return;
        }
        let creative = player.gamemode.load() == GameMode::Creative;
        let Some((ammo_item, ammo)) = Self::take_ammo(player, !creative) else {
            return;
        };

        if !creative && !equipment::consume_backtank_air(player, 1) {
            let mut held = player.inventory.held_item();
            if !held.is_empty() && held.item.registry_key == POTATO_CANNON {
                let _ = held.damage_item(1);
                player.inventory.set_held_item(held);
            }
        }

        let entity = player.get_entity();
        let (yaw, pitch) = player.rotation();
        let yaw_rad = f64::from(yaw).to_radians();
        let pitch_rad = f64::from(pitch).to_radians();
        let look = Vector3::new(
            -yaw_rad.sin() * pitch_rad.cos(),
            -pitch_rad.sin(),
            yaw_rad.cos() * pitch_rad.cos(),
        );
        let eye_pos = entity.pos.load() + Vector3::new(0.0, entity.get_eye_height() - 0.1, 0.0);
        let origin = eye_pos + look * 0.6;
        let speed = HANDHELD_BASE_SPEED * f64::from(ammo.velocity_multiplier);

        fire_volley(
            &player.world(),
            origin,
            look,
            Vector3::default(),
            speed,
            Some(entity),
            ammo_item,
            ammo,
            0.0,
        );
        player.set_item_cooldown(POTATO_CANNON, ammo.reload_ticks);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ammo_table_covers_vanilla_potato_cannon_foods() {
        let potato = ammo_for_item(&Item::POTATO).expect("potato is ammo");
        assert_eq!(potato.damage, 5.0);
        assert_eq!(potato.reload_ticks, 15);
        assert_eq!(potato.split, 1);

        let baked = ammo_for_item(&Item::BAKED_POTATO).expect("baked potato is ammo");
        assert_eq!(baked.on_hit, AmmoHitEffect::SetOnFire(3));

        let poison = ammo_for_item(&Item::POISONOUS_POTATO).expect("poisonous potato is ammo");
        assert_eq!(poison.on_hit, AmmoHitEffect::Poison);

        let berries = ammo_for_item(&Item::SWEET_BERRIES).expect("sweet berries are ammo");
        assert_eq!(berries.split, 3);

        let cake = ammo_for_item(&Item::CAKE).expect("cake is ammo");
        assert!(cake.sticky);

        assert!(ammo_for_item(&Item::COBBLESTONE).is_none());
    }
}
