mod chest;
mod container;
mod furnace;
mod hopper;
pub(crate) mod rail;
mod rideable;
mod tnt;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rand::RngExt;

use crate::{
    entity::{
        Entity, EntityBase, living::LivingEntity, player::Player, projectile::is_abstract_arrow,
    },
    server::Server,
};
use pumpkin_data::Block;
use pumpkin_data::BlockStateId;
use pumpkin_data::block_properties::{PoweredRailLikeProperties, RailShape};
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::wrap_degrees;

use crate::entity::vehicle::vehicle::VehicleEntity;
use crate::mods::create::contraption::cart::{self, CART_ASSEMBLER};
use crate::mods::create::rails_bells::{self, CONTROLLER_RAIL};
use crate::world::World;
use chest::ChestMinecart;
use container::MinecartInventory;
use furnace::FurnaceMinecart;
use hopper::HopperMinecart;
use rideable::RideableMinecart;
use tnt::TntMinecart;

/// `AbstractMinecart.EXITS`: the two sides a rail shape leaves its block by.
const fn exits(shape: RailShape) -> (Vector3<f64>, Vector3<f64>) {
    match shape {
        RailShape::NorthSouth => (Vector3::new(0.0, 0.0, -1.0), Vector3::new(0.0, 0.0, 1.0)),
        RailShape::EastWest => (Vector3::new(-1.0, 0.0, 0.0), Vector3::new(1.0, 0.0, 0.0)),
        RailShape::AscendingEast => (Vector3::new(-1.0, 0.0, 0.0), Vector3::new(1.0, 1.0, 0.0)),
        RailShape::AscendingWest => (Vector3::new(1.0, 0.0, 0.0), Vector3::new(-1.0, 1.0, 0.0)),
        RailShape::AscendingNorth => (Vector3::new(0.0, 0.0, 1.0), Vector3::new(0.0, 1.0, -1.0)),
        RailShape::AscendingSouth => (Vector3::new(0.0, 0.0, -1.0), Vector3::new(0.0, 1.0, 1.0)),
        RailShape::SouthEast => (Vector3::new(0.0, 0.0, 1.0), Vector3::new(1.0, 0.0, 0.0)),
        RailShape::SouthWest => (Vector3::new(0.0, 0.0, 1.0), Vector3::new(-1.0, 0.0, 0.0)),
        RailShape::NorthWest => (Vector3::new(0.0, 0.0, -1.0), Vector3::new(-1.0, 0.0, 0.0)),
        RailShape::NorthEast => (Vector3::new(0.0, 0.0, -1.0), Vector3::new(1.0, 0.0, 0.0)),
    }
}

/// `AbstractMinecart.getDefaultGravity`, on land and in water.
const LAND_GRAVITY: f64 = 0.04;
const WATER_GRAVITY: f64 = 0.005;
/// `AbstractMinecart.getSlopeAdjustment`.
const SLOPE_ADJUSTMENT: f64 = 0.0078125;
/// `AbstractMinecart.getPos`: how far above its block a cart rides a rail.
const RAIL_HEIGHT: f64 = 0.0625;
/// `AbstractMinecart` dimensions (`EntityDimensions.scalable(0.98F, 0.7F)`): where a rider sits.
const RIDER_HEIGHT: f64 = 0.7;
/// `AbstractMinecart.LOWERED_PASSENGER_ATTACHMENT`, for villagers and traders.
const LOWERED_RIDER_HEIGHT: f64 = 0.5;

pub struct MinecartEntity {
    pub vehicle: VehicleEntity,
    kind: MinecartKind,
    /// `AbstractMinecart.flipped`: whether the cart is drawn turned around.
    flipped: AtomicBool,
}

enum MinecartKind {
    Rideable(RideableMinecart),
    Chest(ChestMinecart),
    Furnace(FurnaceMinecart),
    Hopper(HopperMinecart),
    Tnt(TntMinecart),
    Other,
}

impl MinecartEntity {
    pub fn new(mut entity: Entity) -> Self {
        entity.blocks_building = true;
        let kind = match entity.entity_type.id {
            id if id == EntityType::MINECART.id => MinecartKind::Rideable(RideableMinecart),
            id if id == EntityType::CHEST_MINECART.id => MinecartKind::Chest(ChestMinecart::new()),
            id if id == EntityType::FURNACE_MINECART.id => {
                MinecartKind::Furnace(FurnaceMinecart::new())
            }
            id if id == EntityType::HOPPER_MINECART.id => {
                MinecartKind::Hopper(HopperMinecart::new())
            }
            id if id == EntityType::TNT_MINECART.id => MinecartKind::Tnt(TntMinecart::new()),
            _ => MinecartKind::Other,
        };
        Self {
            vehicle: VehicleEntity::new(entity),
            kind,
            flipped: AtomicBool::new(false),
        }
    }

    /// `AbstractMinecart.getMaxSpeed`, with `MinecartFurnace`'s.
    fn max_speed(&self, in_water: bool) -> f64 {
        match &self.kind {
            MinecartKind::Furnace(_) => {
                if in_water {
                    3.0 / 20.0
                } else {
                    4.0 / 20.0
                }
            }
            _ => {
                if in_water {
                    4.0 / 20.0
                } else {
                    8.0 / 20.0
                }
            }
        }
    }

    /// `AbstractMinecart.applyNaturalSlowdown`, with the container and furnace
    /// carts' own.
    fn apply_natural_slowdown(&self) {
        let entity = &self.vehicle.entity;
        let in_water = entity.is_in_water();
        let velocity = entity.velocity.load();
        let slowed = match &self.kind {
            MinecartKind::Furnace(minecart) => {
                minecart.slow_down(in_water, self.is_vehicle(), velocity)
            }
            MinecartKind::Chest(minecart) => {
                container::velocity(entity, minecart.inventory(), velocity)
            }
            MinecartKind::Hopper(minecart) => {
                container::velocity(entity, minecart.inventory(), velocity)
            }
            _ => {
                let friction = if self.is_vehicle() { 0.997 } else { 0.96 };
                let mut velocity = velocity.multiply(friction, 0.0, friction);
                if in_water {
                    velocity = velocity * 0.95;
                }
                velocity
            }
        };
        entity.velocity.store(slowed);
    }

    const fn container(&self) -> Option<&Arc<MinecartInventory>> {
        match &self.kind {
            MinecartKind::Chest(minecart) => Some(minecart.inventory()),
            MinecartKind::Hopper(minecart) => Some(minecart.inventory()),
            _ => None,
        }
    }

    const fn drop_item(&self) -> Option<&'static Item> {
        match &self.kind {
            MinecartKind::Chest(_) => Some(&Item::CHEST_MINECART),
            MinecartKind::Furnace(_) => Some(&Item::FURNACE_MINECART),
            MinecartKind::Hopper(_) => Some(&Item::HOPPER_MINECART),
            MinecartKind::Tnt(_) => Some(&Item::TNT_MINECART),
            _ => None,
        }
    }
}

impl MinecartEntity {
    /// `AbstractMinecart.moveAlongTrack`.
    #[expect(clippy::too_many_lines)]
    fn move_along_track(
        &self,
        caller: &dyn EntityBase,
        world: &Arc<World>,
        rail_pos: BlockPos,
        block: &Block,
        state_id: BlockStateId,
    ) {
        let entity = &self.vehicle.entity;
        let in_water = entity.is_in_water();
        let Some(shape) = rail::shape(block, state_id) else {
            return;
        };
        let start = Self::get_pos(world, entity.pos.load());
        let mut track_y = f64::from(rail_pos.0.y);

        // A powered rail boosts when powered and brakes otherwise.
        let (boosts, mut brakes) = if block.id == Block::POWERED_RAIL.id {
            let powered = PoweredRailLikeProperties::from_state_id(state_id).powered;
            (powered, !powered)
        } else {
            (false, false)
        };

        // A slope pulls the cart down its low end.
        let slope = SLOPE_ADJUSTMENT * if in_water { 0.2 } else { 1.0 };
        let velocity = entity.velocity.load();
        let (velocity, raised) = match shape {
            RailShape::AscendingEast => (
                Vector3::new(velocity.x - slope, velocity.y, velocity.z),
                true,
            ),
            RailShape::AscendingWest => (
                Vector3::new(velocity.x + slope, velocity.y, velocity.z),
                true,
            ),
            RailShape::AscendingNorth => (
                Vector3::new(velocity.x, velocity.y, velocity.z + slope),
                true,
            ),
            RailShape::AscendingSouth => (
                Vector3::new(velocity.x, velocity.y, velocity.z - slope),
                true,
            ),
            _ => (velocity, false),
        };
        entity.velocity.store(velocity);
        if raised {
            track_y += 1.0;
        }

        // The motion is kept along the rail, the way the cart is heading.
        let (first, second) = exits(shape);
        let mut along_x = second.x - first.x;
        let mut along_z = second.z - first.z;
        let along_length = along_x.mul_add(along_x, along_z * along_z).sqrt();
        let velocity = entity.velocity.load();
        if velocity.x * along_x + velocity.z * along_z < 0.0 {
            along_x = -along_x;
            along_z = -along_z;
        }
        let speed = 2.0f64.min(velocity.x.hypot(velocity.z));
        entity.velocity.store(Vector3::new(
            speed * along_x / along_length,
            velocity.y,
            speed * along_z / along_length,
        ));

        // A player walking inside a stopped cart gets it moving.
        let rider = self
            .vehicle
            .entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .cloned();
        let rider = rider.as_ref().and_then(|passenger| passenger.get_player());
        if let Some(player) = rider {
            let rider_velocity = player.get_entity().velocity.load();
            let velocity = entity.velocity.load();
            if rider_velocity
                .x
                .mul_add(rider_velocity.x, rider_velocity.z * rider_velocity.z)
                > 1.0e-4
                && velocity.x.mul_add(velocity.x, velocity.z * velocity.z) < 0.01
            {
                entity.velocity.store(Vector3::new(
                    velocity.x + rider_velocity.x * 0.1,
                    velocity.y,
                    velocity.z + rider_velocity.z * 0.1,
                ));
                brakes = false;
            }
        }

        if brakes {
            let velocity = entity.velocity.load();
            let speed = velocity.x.hypot(velocity.z);
            if speed < 0.03 {
                entity.velocity.store(Vector3::default());
            } else {
                entity.velocity.store(velocity.multiply(0.5, 0.0, 0.5));
            }
        }

        // Snap onto the rail segment, then roll along it.
        let pos = entity.pos.load();
        let first_x = f64::from(rail_pos.0.x) + 0.5 + first.x * 0.5;
        let first_z = f64::from(rail_pos.0.z) + 0.5 + first.z * 0.5;
        let segment_x = f64::from(rail_pos.0.x) + 0.5 + second.x * 0.5 - first_x;
        let segment_z = f64::from(rail_pos.0.z) + 0.5 + second.z * 0.5 - first_z;
        let along = if segment_x == 0.0 {
            pos.z - f64::from(rail_pos.0.z)
        } else if segment_z == 0.0 {
            pos.x - f64::from(rail_pos.0.x)
        } else {
            ((pos.x - first_x) * segment_x + (pos.z - first_z) * segment_z) * 2.0
        };
        entity.set_pos(Vector3::new(
            first_x + segment_x * along,
            track_y,
            first_z + segment_z * along,
        ));

        // `moveMinecartOnRail`: ridden carts move at three quarters.
        let multiplier = if self.is_vehicle() { 0.75 } else { 1.0 };
        let max_speed = self.max_speed(in_water);
        let velocity = entity.velocity.load();
        self.move_entity(
            caller,
            Vector3::new(
                (multiplier * velocity.x).clamp(-max_speed, max_speed),
                0.0,
                (multiplier * velocity.z).clamp(-max_speed, max_speed),
            ),
        );

        // Onto the raised end of a slope, rise with it.
        let pos = entity.pos.load();
        let (cell_x, cell_z) = (pos.x.floor() as i32, pos.z.floor() as i32);
        if cell_x == rail_pos.0.x && cell_z == rail_pos.0.z {
            if first.y != 0.0 {
                entity.set_pos(Vector3::new(pos.x, pos.y + first.y, pos.z));
            } else if second.y != 0.0 {
                entity.set_pos(Vector3::new(pos.x, pos.y + second.y, pos.z));
            }
        }

        self.apply_natural_slowdown();

        // A drop since the start of the tick speeds the cart up, a climb slows it.
        let end = Self::get_pos(world, entity.pos.load());
        if let (Some(start), Some(end)) = (start, &end) {
            let height_change = (start.y - end.y) * 0.05;
            let velocity = entity.velocity.load();
            let speed = velocity.x.hypot(velocity.z);
            if speed > 0.0 {
                entity.velocity.store(velocity.multiply(
                    (speed + height_change) / speed,
                    1.0,
                    (speed + height_change) / speed,
                ));
            }
            let pos = entity.pos.load();
            entity.set_pos(Vector3::new(pos.x, end.y, pos.z));
        }

        // In another block now: the motion turns straight towards it.
        let pos = entity.pos.load();
        let (cell_x, cell_z) = (pos.x.floor() as i32, pos.z.floor() as i32);
        if cell_x != rail_pos.0.x || cell_z != rail_pos.0.z {
            let velocity = entity.velocity.load();
            let speed = velocity.x.hypot(velocity.z);
            entity.velocity.store(Vector3::new(
                speed * f64::from(cell_x - rail_pos.0.x),
                velocity.y,
                speed * f64::from(cell_z - rail_pos.0.z),
            ));
        }

        // `BaseRailBlock.onMinecartPass` (NeoForge): Create's rails answer here.
        match block.name {
            CONTROLLER_RAIL => {
                if let MinecartKind::Furnace(minecart) = &self.kind {
                    minecart.set_push(rails_bells::controller_rail_push(state_id));
                }
                entity.velocity.store(rails_bells::on_minecart_pass(
                    world,
                    &rail_pos,
                    state_id,
                    entity.pos.load(),
                    entity.velocity.load(),
                    0.4,
                ));
            }
            CART_ASSEMBLER => cart::on_minecart_pass(world, &rail_pos, entity.entity_id),
            _ => {}
        }

        // The powered rail's boost; from standing still, only away from a wall.
        if boosts {
            let velocity = entity.velocity.load();
            let speed = velocity.x.hypot(velocity.z);
            if speed > 0.01 {
                entity.velocity.store(Vector3::new(
                    velocity.x + velocity.x / speed * 0.06,
                    velocity.y,
                    velocity.z + velocity.z / speed * 0.06,
                ));
            } else {
                let (mut velocity_x, mut velocity_z) = (velocity.x, velocity.z);
                match shape {
                    RailShape::EastWest => {
                        if Self::is_redstone_conductor(world, rail_pos.west()) {
                            velocity_x = 0.02;
                        } else if Self::is_redstone_conductor(world, rail_pos.east()) {
                            velocity_x = -0.02;
                        }
                    }
                    RailShape::NorthSouth => {
                        if Self::is_redstone_conductor(world, rail_pos.north()) {
                            velocity_z = 0.02;
                        } else if Self::is_redstone_conductor(world, rail_pos.south()) {
                            velocity_z = -0.02;
                        }
                    }
                    _ => {}
                }
                entity
                    .velocity
                    .store(Vector3::new(velocity_x, velocity.y, velocity_z));
            }
        }

        // `MinecartFurnace.moveAlongTrack`: the push turns the way the cart goes.
        if let MinecartKind::Furnace(minecart) = &self.kind {
            minecart.redirect_push(entity.velocity.load());
        }
    }

    /// `AbstractMinecart.comeOffTrack`: no rail, so gravity and friction.
    fn come_off_track(&self, caller: &dyn EntityBase) {
        let entity = &self.vehicle.entity;
        let max_speed = self.max_speed(entity.is_in_water());
        let velocity = entity.velocity.load();
        let velocity = Vector3::new(
            velocity.x.clamp(-max_speed, max_speed),
            velocity.y,
            velocity.z.clamp(-max_speed, max_speed),
        );
        let velocity = if entity.on_ground.load(Ordering::Relaxed) {
            velocity * 0.5
        } else {
            velocity
        };
        entity.velocity.store(velocity);
        self.move_entity(caller, velocity);
        if !entity.on_ground.load(Ordering::Relaxed) {
            let velocity = entity.velocity.load();
            entity.velocity.store(velocity * 0.95);
        }
    }

    /// `AbstractMinecart.getPos`: where a cart at `pos` sits on the rail there,
    /// or `None` off the rails.
    fn get_pos(world: &World, pos: Vector3<f64>) -> Option<Vector3<f64>> {
        let x = pos.x.floor() as i32;
        let mut y = pos.y.floor() as i32;
        let z = pos.z.floor() as i32;
        if rail::is_rail(world.get_block(&BlockPos::new(x, y - 1, z))) {
            y -= 1;
        }
        let (block, state_id) = world.get_block_and_state_id(&BlockPos::new(x, y, z));
        let shape = rail::shape(block, state_id)?;
        let (first, second) = exits(shape);
        let block_y = f64::from(y);
        let first_x = f64::from(x) + 0.5 + first.x * 0.5;
        let first_y = block_y + RAIL_HEIGHT + first.y * 0.5;
        let first_z = f64::from(z) + 0.5 + first.z * 0.5;
        let segment_x = f64::from(x) + 0.5 + second.x * 0.5 - first_x;
        let climb = (block_y + RAIL_HEIGHT + second.y * 0.5 - first_y) * 2.0;
        let segment_z = f64::from(z) + 0.5 + second.z * 0.5 - first_z;
        let along = if segment_x == 0.0 {
            pos.z - f64::from(z)
        } else if segment_z == 0.0 {
            pos.x - f64::from(x)
        } else {
            ((pos.x - first_x) * segment_x + (pos.z - first_z) * segment_z) * 2.0
        };
        let mut cart_y = first_y + climb * along;
        if climb < 0.0 {
            cart_y += 1.0;
        } else if climb > 0.0 {
            cart_y += 0.5;
        }
        Some(Vector3::new(
            first_x + segment_x * along,
            cart_y,
            first_z + segment_z * along,
        ))
    }

    /// `AbstractMinecart.activateMinecart` and its overrides: what a powered
    /// activator rail does to the cart.
    fn activate_minecart(&self, powered: bool) {
        let entity = &self.vehicle.entity;
        match &self.kind {
            MinecartKind::Tnt(minecart) => {
                if powered {
                    minecart.prime(entity, 80);
                }
            }
            MinecartKind::Hopper(minecart) => minecart.set_enabled(powered),
            MinecartKind::Rideable(_) => {
                if !powered {
                    return;
                }
                let riders = entity
                    .passengers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                for rider in &riders {
                    entity.remove_passenger_sync(rider.get_entity().entity_id);
                }
                if self.vehicle.get_hurt_time() == 0 {
                    self.vehicle.set_hurt_dir(-self.vehicle.get_hurt_dir());
                    self.vehicle.set_hurt_time(10);
                    self.vehicle.set_damage(50.0);
                    self.vehicle.send_wobble_metadata();
                }
            }
            _ => {}
        }
    }

    /// The end of `AbstractMinecart.tick`: a moving rideable cart picks up
    /// what it touches and shoves the rest, and carts shove each other.
    fn push_and_pick_up(&self, world: &Arc<World>, caller: &dyn EntityBase) {
        let entity = &self.vehicle.entity;
        let around = entity.bounding_box.load().expand(0.2, 0.0, 0.2);
        let velocity = entity.velocity.load();
        let moving = velocity.x.mul_add(velocity.x, velocity.z * velocity.z) > 0.01;
        if !matches!(self.kind, MinecartKind::Rideable(_)) || !moving {
            for other in world.get_entities_at_box(&around) {
                if !self.has_passenger(other.as_ref())
                    && other.is_pushable()
                    && rail::is_minecart(other.get_entity())
                {
                    other.push(caller);
                }
            }
            return;
        }
        for other in world.get_entities_at_box(&around) {
            if other.get_entity().entity_id == entity.entity_id || !other.is_pushable() {
                continue;
            }
            let picked_up = other.get_player().is_none()
                && other.get_entity().entity_type.id != EntityType::IRON_GOLEM.id
                && !rail::is_minecart(other.get_entity())
                && !self.is_vehicle()
                && !other.is_passenger();
            if picked_up && let Some(minecart) = world.get_entity_by_id(entity.entity_id) {
                entity.add_passenger(minecart, other);
            } else {
                other.push(caller);
            }
        }
        for player in world.get_players_at_box(&around) {
            player.push(caller);
        }
    }

    /// `AbstractMinecart.positionRider`: riders sit on the cart, villagers and
    /// traders a little lower.
    fn position_riders(&self) {
        let entity = &self.vehicle.entity;
        let riders = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let pos = entity.pos.load();
        for rider in riders {
            let lowered = matches!(
                rider.get_entity().entity_type.id,
                id if id == EntityType::VILLAGER.id || id == EntityType::WANDERING_TRADER.id
            );
            rider.get_entity().set_pos(Vector3::new(
                pos.x,
                pos.y
                    + if lowered {
                        LOWERED_RIDER_HEIGHT
                    } else {
                        RIDER_HEIGHT
                    },
                pos.z,
            ));
        }
    }

    /// `BlockStateBase.isRedstoneConductor`: a full block conducts.
    fn is_redstone_conductor(world: &World, pos: BlockPos) -> bool {
        world.get_block_state(&pos).is_full_cube()
    }
}

impl EntityBase for MinecartEntity {
    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        match &self.kind {
            MinecartKind::Chest(minecart) => minecart.write_nbt(nbt),
            MinecartKind::Furnace(minecart) => minecart.write_nbt(nbt),
            MinecartKind::Hopper(minecart) => minecart.write_nbt(nbt),
            MinecartKind::Tnt(minecart) => minecart.write_nbt(nbt),
            MinecartKind::Rideable(_) | MinecartKind::Other => {}
        }
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        match &self.kind {
            MinecartKind::Chest(minecart) => minecart.read_nbt(nbt),
            MinecartKind::Furnace(minecart) => minecart.read_nbt(nbt),
            MinecartKind::Hopper(minecart) => minecart.read_nbt(nbt),
            MinecartKind::Tnt(minecart) => minecart.read_nbt(nbt),
            MinecartKind::Rideable(_) | MinecartKind::Other => {}
        }
    }

    /// `AbstractMinecart.tick`, server side.
    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        self.vehicle.tick();
        let entity = &self.vehicle.entity;
        let world = entity.world.load_full();

        let pos_before = entity.pos.load();
        let yaw_before = entity.yaw.load();

        // `Entity.applyGravity`
        let gravity = if entity.is_in_water() {
            WATER_GRAVITY
        } else {
            LAND_GRAVITY
        };
        let mut velocity = entity.velocity.load();
        velocity.y -= gravity;
        entity.velocity.store(velocity);

        let x = pos_before.x.floor() as i32;
        let mut y = pos_before.y.floor() as i32;
        let z = pos_before.z.floor() as i32;
        if rail::is_rail(world.get_block(&BlockPos::new(x, y - 1, z))) {
            y -= 1;
        }
        let rail_pos = BlockPos::new(x, y, z);
        let (block, state_id) = world.get_block_and_state_id(&rail_pos);
        if rail::is_rail(block) {
            self.move_along_track(caller, &world, rail_pos, block, state_id);
            if block.id == Block::ACTIVATOR_RAIL.id {
                self.activate_minecart(PoweredRailLikeProperties::from_state_id(state_id).powered);
            }
            if block.id == Block::DETECTOR_RAIL.id
                && let Some(server) = world.server.upgrade()
            {
                world.block_registry.on_entity_collision(
                    block,
                    &world,
                    self,
                    &rail_pos,
                    world.get_block_state(&rail_pos),
                    &server,
                );
            }
        } else {
            self.come_off_track(caller);
        }

        // The cart faces the way it went, unless that turns it around: then it
        // is drawn flipped instead.
        let pos = entity.pos.load();
        let dx = pos_before.x - pos.x;
        let dz = pos_before.z - pos.z;
        let mut yaw = yaw_before;
        let mut flipped = self.flipped.load(Ordering::Relaxed);
        if dx * dx + dz * dz > 0.001 {
            yaw = (dz.atan2(dx).to_degrees() as f32) + if flipped { 180.0 } else { 0.0 };
        }
        let turned = wrap_degrees(yaw - yaw_before);
        if turned < -170.0 || turned >= 170.0 {
            yaw += 180.0;
            flipped = !flipped;
        }
        self.flipped.store(flipped, Ordering::Relaxed);
        entity.set_rotation(yaw, 0.0);

        self.push_and_pick_up(&world, caller);
        self.position_riders();

        if let MinecartKind::Furnace(minecart) = &self.kind {
            minecart.tick(entity);
        }
        if let MinecartKind::Tnt(minecart) = &self.kind
            && minecart.tick(entity)
        {
            return;
        }
        if let MinecartKind::Hopper(minecart) = &self.kind {
            minecart.tick(entity);
        }
    }

    fn get_entity(&self) -> &Entity {
        &self.vehicle.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn is_pushable(&self) -> bool {
        true
    }

    /// `AbstractMinecart.getBlockSpeedFactor`: a rail never slows the cart on it.
    fn get_block_speed_factor(&self) -> f32 {
        let entity = self.get_entity();
        if rail::is_rail(entity.world.load().get_block(&entity.block_pos.load())) {
            return 1.0;
        }
        entity.get_block_speed_factor()
    }

    #[allow(clippy::too_many_lines)]
    fn push(&self, entity: &dyn EntityBase) {
        let self_entity = self.get_entity();
        let other_entity = entity.get_entity();

        if self_entity.no_physics.load(Ordering::Relaxed)
            || other_entity.no_physics.load(Ordering::Relaxed)
        {
            return;
        }

        {
            let passengers = self_entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if passengers
                .iter()
                .any(|p| p.get_entity().entity_id == other_entity.entity_id)
            {
                return;
            }
        }
        {
            let passengers = other_entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if passengers
                .iter()
                .any(|p| p.get_entity().entity_id == self_entity.entity_id)
            {
                return;
            }
        }

        let mut xa = other_entity.pos.load().x - self_entity.pos.load().x;
        let mut za = other_entity.pos.load().z - self_entity.pos.load().z;
        let mut dd = xa * xa + za * za;
        if dd >= 1.0E-4 {
            dd = dd.sqrt();
            xa /= dd;
            za /= dd;
            let mut pow = 1.0 / dd;
            if pow > 1.0 {
                pow = 1.0;
            }
            xa *= pow;
            za *= pow;
            xa *= 0.1;
            za *= 0.1;
            xa *= 0.5;
            za *= 0.5;

            let is_other_minecart = rail::is_minecart(other_entity);

            if is_other_minecart {
                // Only carts coming from the side the cart faces bounce off it.
                let dir = Vector3::new(xa, 0.0, za).normalize();
                let facing = Vector3::new(
                    f64::from(self_entity.yaw.load().to_radians().cos()),
                    0.0,
                    f64::from(self_entity.yaw.load().to_radians().sin()),
                )
                .normalize();

                let dot = dir.dot(&facing).abs();
                if dot >= 0.8 {
                    let vel = self_entity.velocity.load();
                    let ovel = other_entity.velocity.load();

                    let is_self_furnace =
                        self_entity.entity_type.id == EntityType::FURNACE_MINECART.id;
                    let is_other_furnace =
                        other_entity.entity_type.id == EntityType::FURNACE_MINECART.id;

                    if is_other_furnace && !is_self_furnace {
                        self_entity.velocity.store(vel.multiply(0.2, 1.0, 0.2));
                        let mut new_self_vel = self_entity.velocity.load();
                        new_self_vel.x += ovel.x - xa;
                        new_self_vel.z += ovel.z - za;
                        self_entity.velocity.store(new_self_vel);
                        self_entity.send_velocity();

                        other_entity.velocity.store(ovel.multiply(0.95, 1.0, 0.95));
                        other_entity.send_velocity();
                    } else if !is_other_furnace && is_self_furnace {
                        other_entity.velocity.store(ovel.multiply(0.2, 1.0, 0.2));
                        let mut new_other_vel = other_entity.velocity.load();
                        new_other_vel.x += vel.x + xa;
                        new_other_vel.z += vel.z + za;
                        other_entity.velocity.store(new_other_vel);
                        other_entity.send_velocity();

                        self_entity.velocity.store(vel.multiply(0.95, 1.0, 0.95));
                        self_entity.send_velocity();
                    } else {
                        #[allow(clippy::manual_midpoint)]
                        let xdd = (ovel.x + vel.x) / 2.0;
                        #[allow(clippy::manual_midpoint)]
                        let zdd = (ovel.z + vel.z) / 2.0;

                        self_entity.velocity.store(vel.multiply(0.2, 1.0, 0.2));
                        let mut new_self_vel = self_entity.velocity.load();
                        new_self_vel.x += xdd - xa;
                        new_self_vel.z += zdd - za;
                        self_entity.velocity.store(new_self_vel);
                        self_entity.send_velocity();

                        other_entity.velocity.store(ovel.multiply(0.2, 1.0, 0.2));
                        let mut new_other_vel = other_entity.velocity.load();
                        new_other_vel.x += xdd + xa;
                        new_other_vel.z += zdd + za;
                        other_entity.velocity.store(new_other_vel);
                        other_entity.send_velocity();
                    }
                }
            } else {
                if !self_entity.has_passengers() && self.is_pushable() {
                    let mut vel = self_entity.velocity.load();
                    vel.x -= xa;
                    vel.z -= za;
                    self_entity.velocity.store(vel);
                    self_entity.send_velocity();
                }

                if !other_entity.has_passengers() && entity.is_pushable() {
                    let mut vel = other_entity.velocity.load();
                    vel.x += xa / 4.0;
                    vel.z += za / 4.0;
                    other_entity.velocity.store(vel);
                    other_entity.send_velocity();
                }
            }
        }
    }

    fn is_collidable(&self, _entity: Option<Box<dyn EntityBase>>) -> bool {
        true
    }

    fn init_data_tracker(&self) {
        self.vehicle.send_wobble_metadata();
        if let MinecartKind::Furnace(minecart) = &self.kind {
            minecart.init_data_tracker(&self.vehicle.entity);
        }
    }

    fn can_hit(&self) -> bool {
        self.vehicle.entity.is_alive()
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        let creative = source
            .and_then(EntityBase::get_player)
            .is_some_and(|player| player.gamemode.load() == GameMode::Creative);

        // Vanilla `MinecartTNT.hurt`: a burning arrow sets the cart off, and the arrow's
        // speed powers the blast.
        if let MinecartKind::Tnt(minecart) = &self.kind
            && let Some(arrow) = source.filter(|source| {
                is_abstract_arrow(source.get_entity().entity_type) && source.is_on_fire()
            })
        {
            let projectile_speed_squared = arrow.get_entity().velocity.load().length_squared();
            minecart.explode(&self.vehicle.entity, projectile_speed_squared);
            if self.vehicle.entity.is_removed() {
                return true;
            }
        }

        let will_break = self.vehicle.entity.is_alive()
            && (creative || self.vehicle.get_damage() + amount * 10.0 > 40.0);

        if let MinecartKind::Tnt(minecart) = &self.kind
            && will_break
            && !creative
        {
            let velocity = self.vehicle.entity.velocity.load();
            let speed_squared = velocity.x.mul_add(velocity.x, velocity.z * velocity.z);
            let ignites = damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_FIRE)
                || damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_EXPLOSION)
                || self.vehicle.entity.fire_ticks.load(Ordering::Relaxed) > 0;
            if ignites || speed_squared >= 0.01 {
                self.vehicle.apply_damage_wobble(amount);
                let fuse = rand::rng().random_range(0..20) + rand::rng().random_range(0..20);
                if self
                    .vehicle
                    .entity
                    .world
                    .load()
                    .level_info
                    .load()
                    .game_rules
                    .tnt_explodes
                {
                    minecart.prime(&self.vehicle.entity, fuse);
                } else {
                    minecart.set_fuse(fuse);
                }
                return true;
            }
        }

        let damaged = self.vehicle.damage_with_context(amount, source);

        if will_break && !creative && self.vehicle.entity.is_removed() {
            let world = self.vehicle.entity.world.load();
            if world.level_info.load().game_rules.entity_drops {
                let position = self.vehicle.entity.block_pos.load();
                if let Some(container) = self.container()
                    && container.claim_drops()
                {
                    container.unpack_loot();
                    let inventory: Arc<dyn Inventory> = container.clone();
                    world.scatter_inventory(&position, &inventory);
                }
                if let Some(item) = self.drop_item() {
                    world.drop_stack(&position, ItemStack::new(1, item));
                }
            }
        }

        damaged
    }

    fn interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        match &self.kind {
            MinecartKind::Chest(minecart) => {
                let custom_name = self.vehicle.entity.custom_name.load().as_ref().clone();
                minecart.interact(custom_name, player);
                true
            }
            MinecartKind::Furnace(minecart) => {
                minecart.interact(&self.vehicle.entity, player, item_stack)
            }
            MinecartKind::Hopper(minecart) => {
                let custom_name = self.vehicle.entity.custom_name.load().as_ref().clone();
                minecart.interact(custom_name, player);
                true
            }
            MinecartKind::Rideable(_) => RideableMinecart::interact(&self.vehicle.entity, player),
            MinecartKind::Tnt(_) | MinecartKind::Other => false,
        }
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}
