//! Create's seats: the blocks one sits on, and the `create:seat` entity the
//! one sitting rides. `C:` is `com.simibubi.create.content.contraptions.actors.seat`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockId, BlockState, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetEntityCollisionShapeArgs, OnLandedUponArgs, OnPlaceArgs,
    PathComputationType, UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs,
    stop_vertical_movement_after_fall,
};
use crate::entity::Entity;
use crate::entity::EntityBase;
use crate::entity::living::LivingEntity;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::is_item;
use crate::net::bedrock::BedrockClient;
use crate::server::Server;
use crate::world::World;

/// `AllEntityTypes.SEAT`.
pub const SEAT: &str = "create:seat";

/// `AllShapes.SEAT_COLLISION_PLAYERS`: how high a seat is to a player, who
/// sinks into it as far as the player sitting does.
const SEAT_COLLISION_PLAYERS_HEIGHT: f64 = 3.0 / 16.0;
/// `SeatBlock.updateEntityAfterFallOn`: how much of a fall a seat returns.
const SEAT_BOUNCE: f64 = 0.66;

/// The seat blocks' colours, `create:<colour>_seat`.
const SEAT_COLOURS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

// ---------------------------------------------------------------------------
// Seat entity (`SeatEntity`).
// ---------------------------------------------------------------------------

/// Create's `SeatEntity`: what a sitter rides. It stays where it was made
/// and is gone as soon as nobody rides it or its seat block is.
pub struct SeatEntity {
    entity: Entity,
}

impl SeatEntity {
    /// `sitDown`: the seat at the middle of `pos`, where the clients expect
    /// it; `None` when the profile does not know it.
    pub fn spawn(world: &Arc<World>, pos: BlockPos) -> Option<Arc<Self>> {
        let entity_type = EntityType::from_name(SEAT)?;
        let position = Vector3::new(
            f64::from(pos.0.x) + 0.5,
            f64::from(pos.0.y),
            f64::from(pos.0.z) + 0.5,
        );
        let entity = Entity::new(Arc::clone(world), position, entity_type);
        entity.no_physics.store(true, Ordering::Relaxed);
        let seat = Arc::new(Self { entity });
        world.spawn_entity(seat.clone());
        Some(seat)
    }

    /// The entity a saved seat is read into (`EntityType.create`).
    pub(crate) fn from_entity(entity: Entity) -> Arc<Self> {
        entity.no_physics.store(true, Ordering::Relaxed);
        Arc::new(Self { entity })
    }

    fn riders(&self) -> Vec<Arc<dyn EntityBase>> {
        self.entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl EntityBase for SeatEntity {
    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    /// `tick`: a seat nobody rides, or that lost its block, is removed.
    /// `positionRider`: whatever rides it that is not a player is placed on
    /// it; a player's own client places them.
    fn tick(&self, _caller: &dyn EntityBase, _server: &Server) {
        let world = self.entity.world.load();
        let block_present = mods::block_has_tag(
            world.get_block(&self.entity.block_pos.load()),
            "create:seats",
        );
        if !block_present && let Some(seat) = world.get_entity_by_id(self.entity.entity_id) {
            self.entity.eject_passengers(&seat);
        }
        for passenger in self.riders() {
            // Vanilla's `Entity.remove` has a rider stop riding: one that was
            // killed or discarded is let go here.
            if passenger.get_entity().is_removed() {
                self.entity
                    .remove_passenger_sync(passenger.get_entity().entity_id);
            }
        }
        let riders = self.riders();
        if riders.is_empty() || !block_present {
            self.entity.remove();
            return;
        }
        let position = self.entity.pos.load();
        for passenger in riders {
            if passenger.get_player().is_some() {
                continue;
            }
            passenger.get_entity().set_pos(Vector3::new(
                position.x,
                position.y + 0.0625,
                position.z,
            ));
        }
    }

    fn is_pushable(&self) -> bool {
        false
    }

    fn is_pushed_by_fluids(&self) -> bool {
        false
    }

    fn is_immune_to_explosion(&self) -> bool {
        true
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        _amount: f32,
        _damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        _source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        false
    }

    fn interact(&self, _player: &Arc<Player>, _item_stack: &mut ItemStack) -> bool {
        false
    }

    fn write_custom_nbt(&self, _nbt: &mut NbtCompound) {}

    fn send_bedrock_spawn_packet(&self, _client: &BedrockClient) {
        // Bedrock has no Create to carry the seat.
    }
}

/// Every seat entity in the block at `pos`, as `getEntitiesOfClass` finds
/// them in the block's box.
pub(super) fn seats_at(world: &World, pos: &BlockPos) -> Vec<Arc<dyn EntityBase>> {
    world
        .entities
        .load()
        .iter()
        .filter(|entity| {
            entity
                .cast_any()
                .downcast_ref::<SeatEntity>()
                .is_some_and(|seat| seat.entity.block_pos.load() == *pos)
        })
        .cloned()
        .collect()
}

/// `SeatEntity.isVehicle`: somebody rides a seat in the block at `pos`.
#[must_use]
pub(in crate::mods::create) fn occupied_seat_at(world: &World, pos: &BlockPos) -> bool {
    seats_at(world, pos).iter().any(|seat| {
        !seat
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    })
}

/// `entity.getRootVehicle() instanceof SeatEntity`: what `entity` rides, in
/// the end, is a Create seat.
#[must_use]
pub(in crate::mods::create) fn rides_a_seat(entity: &Arc<dyn EntityBase>) -> bool {
    let mut current = Arc::clone(entity);
    while let Some(vehicle) = current.get_entity().get_vehicle() {
        current = vehicle;
    }
    current.get_entity().entity_type.resource_name == SEAT
}

/// `SeatBlock.sitDown`: the seat `passenger` rides, and them on it.
pub(super) fn sit_down(world: &Arc<World>, pos: BlockPos, passenger: Arc<dyn EntityBase>) {
    let Some(seat) = SeatEntity::spawn(world, pos) else {
        return;
    };
    let seat: Arc<dyn EntityBase> = seat;
    seat.get_entity().add_passenger(seat.clone(), passenger);
}

/// `SeatBlock.getLeashed`: a mob the player leads on a leash sits instead
/// of the player.
pub(super) fn leashed(world: &Arc<World>, player: &Arc<Player>) -> Option<Arc<dyn EntityBase>> {
    let player_box = player
        .get_entity()
        .bounding_box
        .load()
        .expand(10.0, 10.0, 10.0);
    world
        .entities
        .load()
        .iter()
        .find(|entity| {
            let holder = entity
                .get_entity()
                .leashed_to
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            holder.as_ref().is_some_and(|holder| {
                holder.get_entity().entity_id == player.entity_id()
                    && can_be_picked_up(entity.as_ref())
                    && player_box.intersects(&entity.get_entity().bounding_box.load())
            })
        })
        .cloned()
}

/// `SeatBlock.canBePickedUp`: a friendly living thing that is not a player,
/// a shulker, or in `create:ignore_seat`; `seatHostileMobs` is off.
pub(super) fn can_be_picked_up(entity: &dyn EntityBase) -> bool {
    let entity_type = entity.get_entity().entity_type;
    entity_type != &EntityType::SHULKER
        && entity.get_player().is_none()
        && !mods::entity_has_tag(entity_type, "create:ignore_seat")
        && entity_type.category.is_friendly
        && entity.get_living_entity().is_some()
}

// ---------------------------------------------------------------------------
// Seat blocks (`SeatBlock`).
// ---------------------------------------------------------------------------

/// The colour of the dye `stack` is, if it is one: `DyeColor.getColor`.
fn dye_colour(stack: &ItemStack) -> Option<&'static str> {
    SEAT_COLOURS
        .iter()
        .copied()
        .find(|colour| is_item(stack, &format!("minecraft:{colour}_dye")))
}

/// `AllBlocks.SEATS.get(color)`.
fn seat_of(colour: &str) -> Option<&'static Block> {
    Block::from_registry_key(&format!("create:{colour}_seat"))
}

/// A seat block's colour.
fn colour_of(block: &Block) -> Option<&'static str> {
    let colour = block.name.strip_prefix("create:")?.strip_suffix("_seat")?;
    SEAT_COLOURS.iter().copied().find(|known| *known == colour)
}

/// Create's `SeatBlock`: a click seats the player (or their leashed mob) on
/// a `create:seat` entity, and a dye of another colour recolours it.
pub struct SeatBlock;

impl BlockMetadata for SeatBlock {
    fn ids() -> Box<[BlockId]> {
        let names: Vec<String> = SEAT_COLOURS
            .iter()
            .map(|colour| format!("create:{colour}_seat"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        crate::mods::ported_blocks("create", &names)
    }
}

impl BlockBehaviour for SeatBlock {
    /// `ProperWaterloggedBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        set_props(
            args.block,
            args.block.default_state.id,
            &[("waterlogged", bool_str(args.replacing.water_source()))],
        )
    }

    /// `useItemOn`: sneaking passes; a dye of another colour recolours the
    /// seat; otherwise the player sits, taking their seat from whoever had
    /// it, unless that is a player.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if let Some(colour) = dye_colour(args.item_stack)
            && colour_of(args.block) != Some(colour)
        {
            // `BlockHelper.copyProperties`: the new seat keeps its water.
            let waterlogged =
                mods::state_prop(args.world.get_block_state_id(args.position), "waterlogged")
                    .unwrap_or("false");
            if let Some(next) = seat_of(colour) {
                let state = set_props(next, next.default_state.id, &[("waterlogged", waterlogged)]);
                args.world
                    .set_block_state(args.position, state, BlockFlags::NOTIFY_ALL);
            }
            return BlockActionResult::Success;
        }
        let world = Arc::clone(args.world);
        let player: Arc<dyn EntityBase> = args.player.clone();
        if let Some(seat) = seats_at(&world, args.position).into_iter().next() {
            let taken = seat
                .get_entity()
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|passenger| passenger.get_player().is_some());
            if taken {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            seat.get_entity().eject_passengers(&seat);
            seat.get_entity().add_passenger(seat.clone(), player);
        } else {
            let sitter = leashed(&world, args.player).unwrap_or(player);
            sit_down(&world, *args.position, sitter);
        }
        BlockActionResult::Success
    }

    /// `fallOn`: half the fall damage.
    fn on_landed_upon(&self, args: OnLandedUponArgs<'_>) {
        if let Some(living) = args.entity.get_living_entity() {
            living.handle_fall_damage(args.entity, args.fall_distance * 0.5, 1.0);
        }
    }

    /// `updateEntityAfterFallOn`: a mob that can sit lands sitting; a
    /// sneaking entity stops; anything else bounces.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        let entity = args.entity;
        let base = entity.get_entity();
        let pos = base.block_pos.load();
        let world = base.world.load_full();
        if entity.get_player().is_none()
            && can_be_picked_up(entity)
            && mods::block_has_tag(world.get_block(&pos), "create:seats")
            && seats_at(&world, &pos).is_empty()
            && let Some(passenger) = world.get_entity_by_id(base.entity_id)
        {
            sit_down(&world, pos, passenger);
        } else if base.is_sneaking() {
            stop_vertical_movement_after_fall(entity);
        } else {
            let velocity = base.velocity.load();
            if velocity.y < 0.0 {
                let factor = if entity.get_living_entity().is_some() {
                    1.0
                } else {
                    0.8
                };
                base.velocity.store(Vector3::new(
                    velocity.x,
                    -velocity.y * SEAT_BOUNCE * factor,
                    velocity.z,
                ));
            }
        }
    }

    /// `getCollisionShape`: lower to a player than the shape the clients
    /// compute their own collisions from.
    fn get_entity_collision_shapes(
        &self,
        args: GetEntityCollisionShapeArgs<'_>,
    ) -> Option<Vec<BoundingBox>> {
        args.entity.get_player().is_some().then(|| {
            let mut shape = BoundingBox::from_block(args.position);
            shape.max.y = shape.min.y + SEAT_COLLISION_PLAYERS_HEIGHT;
            vec![shape]
        })
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}
