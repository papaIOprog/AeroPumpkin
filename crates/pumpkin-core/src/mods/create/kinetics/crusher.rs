//! Create's crushing wheels: two wheels turning against each other with a
//! controller between them that pulls what enters it through and crushes
//! it. `C:` is `com.simibubi.create.content.kinetics.crusher`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::damage::DamageType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::{self, ProcessingRecipe};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::Difficulty;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::belt::{self, axis_step};
use super::blocks::{axis_name, count_down};
use super::processing::{ProcessingInventory, apply_recipe};
use super::rotation::nearest;
use super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::entities::BlockEntity;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetEntityCollisionShapeArgs,
    OnEntityCollisionArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnStateReplacedArgs,
    PathComputationType, PlacedArgs,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;
use pumpkin_data::{Block, BlockDirection, BlockStateId};

/// The block entity type of the wheel, as the clients name it.
pub const WHEEL: &str = "create:crushing_wheel";
/// The block entity type of the controller.
pub const CONTROLLER: &str = "create:crushing_wheel_controller";
/// `CStress.setImpact` on the crushing wheel.
const IMPACT: f32 = 8.0;
/// `CKinetics.crushingDamage`.
const CRUSHING_DAMAGE: f32 = 4.0;
const CRUSHING: &str = "create:crushing";
const MILLING: &str = "create:milling";
/// `itemInserted`: the time an item without a recipe takes.
const NO_RECIPE_TIME: f32 = 100.0;

/// The `axis` property of a wheel's state.
fn wheel_axis(state: BlockStateId) -> Option<Axis> {
    match mods::state_prop(state, "axis") {
        Some("x") => Some(Axis::X),
        Some("y") => Some(Axis::Y),
        Some("z") => Some(Axis::Z),
        _ => None,
    }
}

const fn axis_unit(axis: Axis) -> Vector3<i32> {
    match axis {
        Axis::X => Vector3::new(1, 0, 0),
        Axis::Y => Vector3::new(0, 1, 0),
        Axis::Z => Vector3::new(0, 0, 1),
    }
}

fn is_controller(world: &World, position: &BlockPos) -> bool {
    world.get_block(position).name == "create:crushing_wheel_controller"
}

/// The wheel's block entity at `position`.
fn wheel_at(world: &World, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    let entity = world.get_block_entity(position)?;
    as_wheel(&entity).is_some().then_some(entity)
}

fn as_wheel(entity: &Arc<dyn BlockEntity>) -> Option<&CrushingWheelBlockEntity> {
    entity.as_any().downcast_ref()
}

/// The controller's block entity at `position`.
pub fn controller_at(world: &World, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    let entity = world.get_block_entity(position)?;
    as_controller(&entity).is_some().then_some(entity)
}

pub(super) fn as_controller(
    entity: &Arc<dyn BlockEntity>,
) -> Option<&CrushingWheelControllerBlockEntity> {
    entity.as_any().downcast_ref()
}

/// Create's `CrushingWheelBlockEntity`.
pub struct CrushingWheelBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    /// `setLazyTickRate(20)`: the controllers are seen to every so many
    /// ticks.
    ticks: AtomicU32,
}

impl CrushingWheelBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            ticks: AtomicU32::new(0),
        }
    }

    pub(crate) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let wheel = Self::new(position);
        *wheel.lock_kinetic() = kinetics::read_nbt(nbt);
        wheel
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getSpeed`: 0 while over-stressed.
    fn speed(&self) -> f32 {
        let data = self.lock_kinetic();
        if data.over_stressed { 0.0 } else { data.speed }
    }

    /// `fixControllers`.
    fn fix_controllers(&self, world: &Arc<World>) {
        for direction in BlockDirection::all() {
            update_controllers(world, &self.position, direction);
        }
    }
}

/// `CrushingWheelBlock.updateControllers` for the wheel at `position` and
/// its side `side`: the controller between it and a second wheel is made,
/// kept or removed, and told how fast to crush.
fn update_controllers(world: &Arc<World>, position: &BlockPos, side: BlockDirection) {
    let (_, state) = world.get_block_and_state(position);
    let Some(axis) = wheel_axis(state.id) else {
        return;
    };
    if side.to_axis() == axis {
        return;
    }
    let controller_pos = position.offset(side.to_offset());
    let other_pos = position.offset(side.to_offset() * 2);
    let (controller_block, controller_state) = world.get_block_and_state(&controller_pos);
    let exists = controller_block.name == "create:crushing_wheel_controller";
    let valid = exists && mods::state_prop(controller_state.id, "valid") == Some("true");
    let old_facing = exists.then(|| facing(controller_state.id)).flatten();
    let mut should_exist = false;
    let mut should_be_valid = false;
    let mut new_facing = BlockDirection::Down;
    let (other_block, other_state) = world.get_block_and_state(&other_pos);
    if other_block.name == "create:crushing_wheel" {
        should_exist = true;
        let (be, other) = (wheel_at(world, position), wheel_at(world, &other_pos));
        if let (Some(be), Some(other)) = (be, other)
            && let (Some(be), Some(other)) = (as_wheel(&be), as_wheel(&other))
        {
            let (speed, other_speed) = (be.speed(), other.speed());
            if (speed > 0.0) != (other_speed > 0.0) && speed != 0.0 && other_speed != 0.0 {
                // The way the controller faces: its own axis, the wheel's
                // crossed with the side's, by the wheel's sign and the
                // side's way.
                let controller_axis_direction = speed.signum().round() as i32 * axis_step(side);
                let cross = axis_unit(axis).cross(&axis_unit(side.to_axis()));
                new_facing = nearest(cross * controller_axis_direction);
                should_be_valid = true;
            }
        }
        if wheel_axis(other_state.id) != Some(axis) {
            should_exist = false;
        }
    }
    if !should_exist {
        if exists {
            world.set_block_state(
                &controller_pos,
                Block::AIR.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }
        return;
    }
    if !exists && !controller_state.replaceable() {
        return;
    }
    if !exists || valid != should_be_valid || old_facing != Some(new_facing) {
        let Some(controller) = Block::from_registry_key("create:crushing_wheel_controller") else {
            return;
        };
        let next = mods::state_with(
            controller,
            &[
                ("valid", if should_be_valid { "true" } else { "false" }),
                ("facing", direction_name(new_facing)),
            ],
        );
        if let Some(next) = next {
            world.set_block_state(&controller_pos, next.id, BlockFlags::NOTIFY_ALL);
        }
    }
    update_speed(world, &controller_pos);
}

/// `CrushingWheelControllerBlock.updateSpeed`: a valid controller crushes
/// at the pace of the wheel across its side of it.
fn update_speed(world: &Arc<World>, position: &BlockPos) {
    let Some(entity) = controller_at(world, position) else {
        return;
    };
    let Some(controller) = as_controller(&entity) else {
        return;
    };
    let (_, state) = world.get_block_and_state(position);
    if mods::state_prop(state.id, "valid") != Some("true") {
        if controller.crushing_speed() != 0.0 {
            controller.set_crushing_speed(0.0);
            world.update_block_entity(&entity);
        }
        return;
    }
    for direction in BlockDirection::all() {
        let neighbour = position.offset(direction.to_offset());
        let (block, state) = world.get_block_and_state(&neighbour);
        if block.name == "create:crushing_wheel"
            && wheel_axis(state.id).is_some_and(|axis| axis != direction.to_axis())
            && let Some(wheel) = wheel_at(world, &neighbour)
            && let Some(wheel) = as_wheel(&wheel)
        {
            controller.set_crushing_speed((wheel.speed() / 50.0).abs());
            world.update_block_entity(&entity);
            break;
        }
    }
}

/// What a controller remembers of the entity it crushes.
#[derive(Default)]
struct Processing {
    /// `processingEntity`: its id and its `entityUUID`.
    entity: Option<(i32, uuid::Uuid)>,
    /// `entityUUID` after a load, until the entity is found again.
    search: Option<uuid::Uuid>,
}

/// Create's `CrushingWheelControllerBlockEntity`.
pub struct CrushingWheelControllerBlockEntity {
    position: BlockPos,
    processing: Mutex<Processing>,
    inventory: Mutex<ProcessingInventory>,
    /// `crushingspeed`.
    crushing_speed: Mutex<f32>,
    /// The entities this controller threw out, which pass back through it
    /// (`BypassCrushingWheel`), by id.
    bypass: Mutex<Vec<i32>>,
}

impl CrushingWheelControllerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            processing: Mutex::new(Processing::default()),
            inventory: Mutex::new(ProcessingInventory::new()),
            crushing_speed: Mutex::new(0.0),
            bypass: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let controller = Self::new(position);
        let inventory = ProcessingInventory::from_nbt(
            &nbt.get_compound("Inventory").cloned().unwrap_or_default(),
        );
        let occupied = !inventory.is_empty();
        *controller.lock_inventory() = inventory;
        *controller.lock_crushing_speed() = nbt.get_float("Speed").unwrap_or(0.0);
        if !occupied && let Some([a, b, c, d]) = nbt.get_int_array("Entity") {
            let most = (u64::from(*a as u32) << 32) | u64::from(*b as u32);
            let least = (u64::from(*c as u32) << 32) | u64::from(*d as u32);
            controller.lock_processing().search = Some(uuid::Uuid::from_u64_pair(most, least));
        }
        controller
    }

    fn lock_processing(&self) -> MutexGuard<'_, Processing> {
        self.processing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_inventory(&self) -> MutexGuard<'_, ProcessingInventory> {
        self.inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_crushing_speed(&self) -> MutexGuard<'_, f32> {
        self.crushing_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_bypass(&self) -> MutexGuard<'_, Vec<i32>> {
        self.bypass
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn crushing_speed(&self) -> f32 {
        *self.lock_crushing_speed()
    }

    fn set_crushing_speed(&self, speed: f32) {
        *self.lock_crushing_speed() = speed;
    }

    /// `isOccupied`.
    fn is_occupied(&self) -> bool {
        self.lock_processing().entity.is_some() || !self.lock_inventory().is_empty()
    }

    /// Whether `entity` is the one being crushed.
    fn is_processing(&self, entity: &dyn EntityBase) -> bool {
        self.lock_processing()
            .entity
            .is_some_and(|(id, _)| id == entity.get_entity().entity_id)
    }

    /// `startCrushing`.
    fn start_crushing(&self, entity: &dyn EntityBase) {
        let base = entity.get_entity();
        self.lock_processing().entity = Some((base.entity_id, base.entity_uuid));
    }

    /// `clear`.
    fn clear_entity(&self) {
        self.lock_processing().entity = None;
    }

    /// Whether the controller threw `entity` out, so it passes through.
    fn bypasses(&self, entity: &dyn EntityBase) -> bool {
        self.lock_bypass().contains(&entity.get_entity().entity_id)
    }

    /// `findRecipe`: crushing first, then milling.
    fn find_recipe(stack: &ItemStack) -> Option<&'static ProcessingRecipe> {
        mods::processing_recipe(CRUSHING, stack.item)
            .or_else(|| mods::processing_recipe(MILLING, stack.item))
    }

    /// `findRecipe` of the item in the first slot.
    fn recipe_of(inventory: &ProcessingInventory) -> Option<&'static ProcessingRecipe> {
        Self::find_recipe(&inventory.stacks[0])
    }

    /// `itemInserted`: how long the item takes.
    fn item_inserted(inventory: &mut ProcessingInventory) {
        let recipe = Self::recipe_of(inventory);
        inventory.remaining_time = recipe.map_or(NO_RECIPE_TIME, |recipe| recipe.time as f32);
        inventory.applied_recipe = false;
    }

    /// `supportsDirectBeltInput`: from below, or from the way it faces.
    pub(super) fn takes_from_side(&self, world: &World, side: BlockDirection) -> bool {
        self.facing(world)
            .is_some_and(|facing| facing == BlockDirection::Down || facing == side)
    }

    fn facing(&self, world: &World) -> Option<BlockDirection> {
        facing(world.get_block_state_id(&self.position))
    }

    /// `ProcessingInventory.insertItem` into the first slot from a belt,
    /// a saw or the like: what did not go in; only asked when `simulate`.
    pub(super) fn insert_stack(
        &self,
        world: &Arc<World>,
        stack: &ItemStack,
        simulate: bool,
    ) -> ItemStack {
        let mut inventory = self.lock_inventory();
        // `isItemValid`: the first slot, while nothing else is in the way.
        if !inventory.is_empty() || self.lock_processing().entity.is_some() {
            return stack.clone();
        }
        let accepted = stack.item_count.min(stack.get_max_stack_size());
        if !simulate {
            inventory.stacks[0] = stack.copy_with_count(accepted);
            Self::item_inserted(&mut inventory);
            drop(inventory);
            self.send_data(world);
        }
        let remainder = stack.item_count - accepted;
        if remainder > 0 {
            stack.copy_with_count(remainder)
        } else {
            ItemStack::EMPTY.clone()
        }
    }

    /// `checkEntityForProcessing`: whether the controller takes `entity`
    /// now. Creative players, and every player in peace, are left alone.
    fn takes_now(&self, world: &World, entity: &dyn EntityBase) -> bool {
        if self.crushing_speed() == 0.0 || self.is_occupied() || self.bypasses(entity) {
            return false;
        }
        let player = entity.get_player();
        let peaceful = world.level_info.load().difficulty == Difficulty::Peaceful;
        player.is_none_or(|player| !player.is_creative()) && player.is_none_or(|_| !peaceful)
    }

    /// `CrushingWheelControllerBlockEntity.tick`.
    fn tick_controller(&self, world: &Arc<World>) {
        {
            let mut processing = self.lock_processing();
            if let Some(uuid) = processing.search.take() {
                processing.entity = world.get_entity_by_uuid(uuid).map(|entity| {
                    let base = entity.get_entity();
                    (base.entity_id, base.entity_uuid)
                });
            }
        }
        if !self.is_occupied() {
            return;
        }
        let crushing_speed = self.crushing_speed();
        if crushing_speed == 0.0 {
            return;
        }
        let speed = crushing_speed * 4.0;
        let center = self.position.to_centered_f64();
        let (_, state) = world.get_block_and_state(&self.position);
        let facing = facing(state.id).unwrap_or(BlockDirection::Down);
        let axis = facing.to_axis();
        let offset = f64::from(axis_step(facing));
        let mut out_speed = Vector3::new(0.0, 0.0, 0.0);
        let mut out_pos = center;
        match axis {
            Axis::X => {
                out_speed.x = 0.25 * offset;
                out_pos.x += 0.55 * offset;
            }
            Axis::Y => {
                if offset == 1.0 {
                    out_speed.y = 0.5;
                }
                out_pos.y += 0.55 * offset;
            }
            Axis::Z => {
                out_speed.z = 0.25 * offset;
                out_pos.z += 0.55 * offset;
            }
        }
        let entity = self.lock_processing().entity;
        match entity {
            None => self.crush_inventory(world, speed, facing, &out_pos, &out_speed),
            Some((id, _)) => match world.get_entity_by_id(id) {
                Some(entity) if self.inside(entity.get_entity()) => {
                    self.pull_entity(world, &entity, facing, offset, speed, &out_pos);
                }
                _ => self.clear_entity(),
            },
        }
    }

    /// Whether the entity is alive and near enough to be drawn through:
    /// its box meets the controller's block, grown by half a block.
    fn inside(&self, base: &crate::entity::Entity) -> bool {
        if !base.is_alive() {
            return false;
        }
        let block = BoundingBox::new(
            self.position.0.to_f64(),
            self.position.0.to_f64().add_raw(1.0, 1.0, 1.0),
        )
        .expand_all(0.5);
        base.bounding_box.load().intersects(&block)
    }

    /// The tick without an entity: the item takes its time, turns into its
    /// results, and leaves.
    fn crush_inventory(
        &self,
        world: &Arc<World>,
        speed: f32,
        facing: BlockDirection,
        out_pos: &Vector3<f64>,
        out_speed: &Vector3<f64>,
    ) {
        let mut inventory = self.lock_inventory();
        let count = inventory.stacks[0].item_count;
        // A stack is slower by the base-2 logarithm of its size until its
        // recipe is applied.
        let divisor = if inventory.applied_recipe {
            1.0
        } else {
            (count as f32).log(2.0)
        };
        let processing_speed = (speed / divisor).clamp(0.25, 20.0);
        inventory.remaining_time -= processing_speed;
        if inventory.remaining_time < 20.0 && !inventory.applied_recipe {
            if let Some(recipe) = Self::find_recipe(&inventory.stacks[0]) {
                apply_recipe(&mut inventory, recipe);
            } else {
                inventory.clear();
            }
            inventory.applied_recipe = true;
            drop(inventory);
            self.send_data(world);
        } else if inventory.remaining_time <= 0.0 {
            inventory.remaining_time = 0.0;
            let axis = facing.to_axis();
            // The block below and beyond takes the results.
            if facing != BlockDirection::Up {
                let next = self
                    .position
                    .down()
                    .offset(facing.to_offset() * i32::from(axis != Axis::Y));
                if let Some(input) = belt::direct_input_at(world, &next) {
                    if !belt::can_insert_from_side(&input, world, facing) {
                        return;
                    }
                    let mut changed = false;
                    for stack in &mut inventory.stacks {
                        if stack.is_empty() {
                            continue;
                        }
                        let before = stack.clone();
                        let remainder = belt::insert_from_side(&input, world, stack, facing);
                        if !ItemStack::are_equal(&remainder, &before) {
                            *stack = remainder;
                            changed = true;
                        }
                    }
                    drop(inventory);
                    if changed {
                        self.send_data(world);
                    }
                    return;
                }
            }
            let stacks: Vec<ItemStack> = inventory
                .stacks
                .iter()
                .filter(|stack| !stack.is_empty())
                .cloned()
                .collect();
            inventory.clear();
            drop(inventory);
            for stack in stacks {
                if let Some(item) = world.drop_stack_at(*out_pos, *out_speed, stack) {
                    self.lock_bypass().push(item.get_entity().entity_id);
                }
            }
            self.send_data(world);
        }
    }

    /// The tick with an entity: it is drawn through, an item is taken when
    /// it passed the middle, anything else is hurt.
    fn pull_entity(
        &self,
        world: &Arc<World>,
        entity: &Arc<dyn EntityBase>,
        facing: BlockDirection,
        offset: f64,
        speed: f32,
        out_pos: &Vector3<f64>,
    ) {
        let base = entity.get_entity();
        let pos = base.pos.load();
        let axis = facing.to_axis();
        let sneaking = base.is_sneaking();
        let x_motion = if sneaking {
            0.0
        } else {
            (f64::from(self.position.0.x) + 0.5 - pos.x) / 2.0
        };
        let z_motion = if sneaking {
            0.0
        } else {
            (f64::from(self.position.0.z) + 0.5 - pos.z) / 2.0
        };
        let movement = (f64::from(-speed / 4.0)).max(-0.5) * -offset;
        let mut velocity = Vector3::new(x_motion, 0.0, z_motion);
        match axis {
            Axis::X => velocity.x = movement,
            Axis::Y => velocity.y = movement,
            Axis::Z => velocity.z = movement,
        }
        if let Some(player) = entity.get_player() {
            player.set_velocity(velocity);
        } else {
            base.set_velocity(velocity);
        }
        if let Some(item) = entity.get_item_entity() {
            item.set_pickup_delay(20);
            // Past the middle, seen from the way out.
            let back = -offset;
            let along = f64::from(match axis {
                Axis::X => self.position.0.x,
                Axis::Y => self.position.0.y,
                Axis::Z => self.position.0.z,
            }) + 0.5;
            let at = match axis {
                Axis::X => pos.x,
                Axis::Y => pos.y,
                Axis::Z => pos.z,
            };
            if at * back < (along - 0.25) * back {
                self.intake_item(world, entity, item);
            }
        } else {
            // What dies of it is moved out first, so its drops come out
            // behind the controller.
            let mut entity_out_pos = *out_pos;
            match axis {
                Axis::X => entity_out_pos.x += 0.5 * offset,
                Axis::Y => entity_out_pos.y += 0.5 * offset,
                Axis::Z => entity_out_pos.z += 0.5 * offset,
            }
            let dying = entity
                .get_living_entity()
                .is_some_and(|living| living.health.load() - CRUSHING_DAMAGE <= 0.0);
            if dying {
                base.set_pos(entity_out_pos);
            }
            entity.damage(entity.as_ref(), CRUSHING_DAMAGE, DamageType::GENERIC);
            if !base.is_alive() {
                base.set_pos(entity_out_pos);
            }
        }
    }

    /// `intakeItem`.
    fn intake_item(&self, world: &Arc<World>, entity: &Arc<dyn EntityBase>, item: &ItemEntity) {
        let stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut inventory = self.lock_inventory();
        inventory.clear();
        inventory.stacks[0] = stack;
        Self::item_inserted(&mut inventory);
        drop(inventory);
        entity.get_entity().remove();
        self.send_data(world);
    }

    /// `sendData`: the clients hear of the controller.
    fn send_data(&self, world: &Arc<World>) {
        if let Some(entity) = controller_at(world, &self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl KineticEntity for CrushingWheelBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        IMPACT
    }

    /// `onSpeedChanged`.
    fn speed_changed(&self, world: &Arc<World>, _previous: f32) {
        self.fix_controllers(world);
    }
}

impl BlockEntity for CrushingWheelBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        // `lazyTick`, every twenty ticks.
        if self
            .ticks
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(20)
        {
            self.fix_controllers(world);
        }
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        WHEEL
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl BlockEntity for CrushingWheelControllerBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick_controller(world);
    }

    /// `onRemove`: what the controller held is dropped.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let at = self.position.to_centered_f64();
        let stacks: Vec<ItemStack> = self
            .lock_inventory()
            .stacks
            .iter()
            .filter(|stack| !stack.is_empty())
            .cloned()
            .collect();
        for stack in stacks {
            world.drop_stack_at(at, Vector3::new(0.0, 0.0, 0.0), stack);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let processing = self.lock_processing();
        let uuid = processing.entity.map(|(_, id)| id).or(processing.search);
        drop(processing);
        if let Some(uuid) = uuid {
            let (most, least) = uuid.as_u64_pair();
            nbt.put(
                "Entity",
                NbtTag::IntArray(vec![
                    (most >> 32) as i32,
                    most as i32,
                    (least >> 32) as i32,
                    least as i32,
                ]),
            );
        }
        nbt.put_compound("Inventory", self.lock_inventory().nbt());
        nbt.put_float("Speed", self.crushing_speed());
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        CONTROLLER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Create's `CrushingWheelBlock`.
pub struct CrushingWheelBlock;

impl BlockMetadata for CrushingWheelBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &["create:crushing_wheel"])
    }
}

impl BlockBehaviour for CrushingWheelBlock {
    /// `RotatedPillarBlock.getStateForPlacement`: the axis of the face
    /// clicked.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        with(
            args.block,
            args.block.default_state.id,
            "axis",
            axis_name(args.direction.to_axis()),
        )
        .unwrap_or(args.block.default_state.id)
    }

    /// `canSurvive`: no controller off its axis, no wheel of another axis
    /// or along its own.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let Some(axis) = wheel_axis(args.state.id) else {
            return true;
        };
        for direction in BlockDirection::all() {
            let neighbour = args.position.offset(direction.to_offset());
            let (block, state) = world.get_block_and_state(&neighbour);
            if block.name == "create:crushing_wheel_controller" && direction.to_axis() != axis {
                return false;
            }
            if block.name == "create:crushing_wheel"
                && (wheel_axis(state.id) != Some(axis) || axis != direction.to_axis())
            {
                return false;
            }
        }
        true
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `onRemove`: the controllers beside it go with it.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let Some(axis) = wheel_axis(args.old_state_id) else {
            return;
        };
        for direction in BlockDirection::all() {
            if direction.to_axis() == axis {
                continue;
            }
            let beside = args.position.offset(direction.to_offset());
            if is_controller(args.world, &beside) {
                args.world.set_block_state(
                    &beside,
                    Block::AIR.default_state.id,
                    BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }

    /// `entityInside`: what stands above a wheel is pushed along it.
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        let base = args.entity.get_entity();
        let pos = base.pos.load();
        if pos.y < f64::from(args.position.0.y) + 1.25 || !base.on_ground.load(Ordering::Relaxed) {
            return;
        }
        let speed = wheel_at(args.world, args.position)
            .and_then(|wheel| as_wheel(&wheel).map(CrushingWheelBlockEntity::speed))
            .unwrap_or(0.0);
        let (mut x, mut z) = (0.0, 0.0);
        match wheel_axis(args.state.id) {
            Some(Axis::X) => {
                z = f64::from(speed / 20.0);
                x += (f64::from(args.position.0.x) + 0.5 - pos.x) * 0.1;
            }
            Some(Axis::Z) => {
                x = f64::from(-speed / 20.0);
                z += (f64::from(args.position.0.z) + 0.5 - pos.z) * 0.1;
            }
            _ => {}
        }
        let velocity = base.velocity.load();
        base.velocity
            .store(Vector3::new(velocity.x + x, velocity.y, velocity.z + z));
    }
}

/// Create's `CrushingWheelControllerBlock`.
pub struct CrushingWheelControllerBlock;

impl BlockMetadata for CrushingWheelControllerBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &["create:crushing_wheel_controller"])
    }
}

impl BlockBehaviour for CrushingWheelControllerBlock {
    /// `updateShape`: the controller's speed follows its wheels.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        update_speed(args.world, args.position);
    }

    /// `entityInside`: what enters a running controller is crushed, and
    /// what is being crushed is stuck in it.
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        if mods::state_prop(args.state.id, "valid") != Some("true") {
            return;
        }
        let Some(entity) = controller_at(args.world, args.position) else {
            return;
        };
        let Some(controller) = as_controller(&entity) else {
            return;
        };
        let Some(facing) = facing(args.state.id) else {
            return;
        };
        if controller.takes_now(args.world, args.entity) {
            controller.start_crushing(args.entity);
        }
        if controller.is_processing(args.entity) {
            let (along, across) = (0.05, 0.25);
            let axis = facing.to_axis();
            args.entity.get_entity().slow_movement(
                args.state,
                Vector3::new(
                    if axis == Axis::X { along } else { across },
                    if axis == Axis::Y { along } else { across },
                    if axis == Axis::Z { along } else { across },
                ),
            );
        }
    }

    /// `getCollisionShape`: nothing for the entity being crushed, for what
    /// the controller threw out, nor for what it takes now, since vanilla's
    /// `entityInside` has taken that before its shape is asked for.
    fn get_entity_collision_shapes(
        &self,
        args: GetEntityCollisionShapeArgs<'_>,
    ) -> Option<Vec<BoundingBox>> {
        let shapes = args
            .state
            .get_block_collision_shapes_at(args.position)
            .collect();
        let Some(entity) = controller_at(args.world, args.position) else {
            return Some(shapes);
        };
        let Some(controller) = as_controller(&entity) else {
            return Some(shapes);
        };
        let Some(facing) = facing(args.state.id) else {
            return Some(shapes);
        };
        let passes = controller.is_processing(args.entity)
            || (controller.bypasses(args.entity) && facing != BlockDirection::Up)
            || (mods::state_prop(args.state.id, "valid") == Some("true")
                && controller.takes_now(args.world, args.entity));
        Some(if passes { Vec::new() } else { shapes })
    }

    fn is_pathfindable(
        &self,
        _state: &pumpkin_data::BlockState,
        _kind: PathComputationType,
    ) -> bool {
        false
    }
}
