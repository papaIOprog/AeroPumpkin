use std::sync::atomic::{AtomicI32, Ordering};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;

use crate::entity::{Entity, EntityBase, player::Player};

pub(super) struct FurnaceMinecart {
    fuel: AtomicI32,
    push: AtomicCell<Vector3<f64>>,
}

impl FurnaceMinecart {
    const FUEL_PER_ITEM: i32 = 3_600;
    const MAX_FUEL: i32 = 32_000;

    pub(super) const fn new() -> Self {
        Self {
            fuel: AtomicI32::new(0),
            push: AtomicCell::new(Vector3::new(0.0, 0.0, 0.0)),
        }
    }

    fn set_fueled(entity: &Entity, fueled: bool) {
        entity.set_synced_data(pumpkin_data::tracked_data::furnace_minecart::LIT, fueled);
    }

    pub(super) fn tick(&self, entity: &Entity) {
        let fuel = self.fuel.load(Ordering::Relaxed);
        if fuel <= 0 {
            self.push.store(Vector3::new(0.0, 0.0, 0.0));
            return;
        }

        let remaining = fuel - 1;
        self.fuel.store(remaining, Ordering::Relaxed);
        if remaining == 0 {
            self.push.store(Vector3::new(0.0, 0.0, 0.0));
            Self::set_fueled(entity, false);
        } else if rand::rng().random_range(0..4) == 0 {
            let mut pos = entity.pos.load();
            pos.y += 0.8;
            entity.world.load().spawn_particle(
                pos,
                Vector3::new(0.0, 0.0, 0.0),
                0.0,
                1,
                Particle::LargeSmoke,
            );
        }
    }

    /// `MinecartFurnace.applyNaturalSlowdown`: the push carries the cart, on
    /// top of `AbstractMinecart.applyNaturalSlowdown`.
    pub(super) fn slow_down(
        &self,
        in_water: bool,
        ridden: bool,
        velocity: Vector3<f64>,
    ) -> Vector3<f64> {
        let push = self.push.load();
        let push_squared = push.x.mul_add(push.x, push.z * push.z);
        let mut velocity = if push_squared > 1.0e-7 {
            let push_length = push_squared.sqrt();
            let push = Vector3::new(push.x / push_length, 0.0, push.z / push_length);
            self.push.store(push);
            let velocity = velocity.multiply(0.8, 0.0, 0.8).add(&push);
            if in_water { velocity * 0.1 } else { velocity }
        } else {
            velocity.multiply(0.98, 0.0, 0.98)
        };

        let friction = if ridden { 0.997 } else { 0.96 };
        velocity = velocity.multiply(friction, 0.0, friction);
        if in_water {
            velocity = velocity * 0.95;
        }
        velocity
    }

    /// `MinecartFurnace.moveAlongTrack`: the push turns the way the cart goes.
    pub(super) fn redirect_push(&self, velocity: Vector3<f64>) {
        let push = self.push.load();
        let push_squared = push.x.mul_add(push.x, push.z * push.z);
        let speed_squared = velocity.x.mul_add(velocity.x, velocity.z * velocity.z);
        if push_squared > 1.0e-4 && speed_squared > 0.001 {
            let speed = speed_squared.sqrt();
            let push_length = push_squared.sqrt();
            self.push.store(Vector3::new(
                velocity.x / speed * push_length,
                0.0,
                velocity.z / speed * push_length,
            ));
        }
    }

    /// `ControllerRailBlock.onMinecartPass` sends a furnace cart its way.
    pub(super) fn set_push(&self, push: Vector3<f64>) {
        self.push.store(push);
    }

    pub(super) fn interact(
        &self,
        entity: &Entity,
        player: &Player,
        item_stack: &mut ItemStack,
    ) -> bool {
        let fuel = self.fuel.load(Ordering::Relaxed);
        let item = item_stack.get_item();
        if (item.id == Item::COAL.id || item.id == Item::CHARCOAL.id)
            && fuel <= Self::MAX_FUEL - Self::FUEL_PER_ITEM
        {
            self.fuel
                .store(fuel + Self::FUEL_PER_ITEM, Ordering::Relaxed);
            item_stack.decrement_unless_creative(player.gamemode.load(), 1);
            if fuel <= 0 {
                Self::set_fueled(entity, true);
            }
        }

        if self.fuel.load(Ordering::Relaxed) > 0 {
            let cart_pos = entity.pos.load();
            let player_pos = player.get_entity().pos.load();
            self.push.store(Vector3::new(
                cart_pos.x - player_pos.x,
                0.0,
                cart_pos.z - player_pos.z,
            ));
        }
        true
    }

    pub(super) fn init_data_tracker(&self, entity: &Entity) {
        Self::set_fueled(entity, self.fuel.load(Ordering::Relaxed) > 0);
    }

    pub(super) fn write_nbt(&self, nbt: &mut NbtCompound) {
        let push = self.push.load();
        nbt.put_double("PushX", push.x);
        nbt.put_double("PushZ", push.z);
        nbt.put_short("Fuel", self.fuel.load(Ordering::Relaxed) as i16);
    }

    pub(super) fn read_nbt(&self, nbt: &NbtCompound) {
        self.push.store(Vector3::new(
            nbt.get_double("PushX").unwrap_or(0.0),
            0.0,
            nbt.get_double("PushZ").unwrap_or(0.0),
        ));
        self.fuel.store(
            i32::from(nbt.get_short("Fuel").unwrap_or(0)),
            Ordering::Relaxed,
        );
    }
}
