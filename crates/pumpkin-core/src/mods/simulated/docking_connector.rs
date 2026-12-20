//! Simulated's docking connector: a block that docks two crafts.
//!
//! Powered, it pushes a plate out in front of it and draws the craft it
//! stands on to any other extended connector within reach that faces it,
//! until the two lock together as one craft sharing a slot and a tank. The
//! pairs, the lock and its constraint are run from
//! [`crate::world::sublevel`] every tick; the block entity here keeps what
//! each connector remembers. `S:` is
//! `dev.simulated_team.simulated.content.blocks.docking_connector`.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, FacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, GetStateForNeighborUpdateArgs,
    OnNeighborUpdateArgs, OnPlaceArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{flag, set_flag};
use crate::mods::create::fluids::{FluidHandler, FluidStack, FluidTank};
use crate::mods::create::logistics::inventory::ItemHandler;
use crate::mods::glue::play_named_sound;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The block and its block entity type, as the clients name them.
pub const ENTITY: &str = "simulated:docking_connector";
const BLOCK: &str = "simulated:docking_connector";
/// The plate an extended connector pushes out in front of it.
pub const PAIRED_BLOCK: &str = "simulated:paired_docking_connector";

/// `SimPhysics.dockingConnectorStrength`: the moment's length, squared.
const STRENGTH: f32 = 1000.0;
/// `DockingConnectorTank`: a thousand droplets, one bucket.
const TANK_CAPACITY: i32 = 1000;
/// `SimBlockConfigs.dockingConnectorFECapacity` and `FEThroughput`.
const FE_CAPACITY: i32 = 10_000;
const FE_THROUGHPUT: i32 = 10_000;

/// How many connectors are loaded; none means the tick has nothing to do.
static LOADED: AtomicUsize = AtomicUsize::new(0);

/// Whether any docking connector is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(Ordering::Relaxed) > 0
}

/// `LerpedFloat` with a linear chaser: the value walks to its target at a
/// fixed pace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chaser {
    pub value: f32,
    pub target: f32,
    speed: f32,
}

impl Chaser {
    /// `LerpedFloat.linear().chase(0, speed, LINEAR)`.
    const fn chasing(speed: f32) -> Self {
        Self {
            value: 0.0,
            target: 0.0,
            speed,
        }
    }

    /// `updateChaseTarget`.
    pub const fn chase(&mut self, target: f32) {
        self.target = target;
    }

    /// `tickChaser` with `Chaser.LINEAR`.
    pub fn tick(&mut self) {
        self.value += (self.target - self.value).clamp(-self.speed, self.speed);
    }
}

/// `DockingConnectorState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockingState {
    Unpowered,
    Extended,
    Locking,
    Locked,
}

/// `ConstraintSmoother`: where the other craft is to end up standing to
/// this one when the pair locks, and where it stands now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Smoother {
    /// The target relative orientation of the two crafts, as the two
    /// connectors face: `(x, y, z, w)`.
    pub target: [f32; 4],
    /// The way from the other tip to this one, in the other craft's frame.
    pub relative_position: Vector3<f64>,
    /// How the crafts stand to each other now: `(x, y, z, w)`.
    pub relative_orientation: [f32; 4],
    /// How far the lock has drawn them, from the feet's animation.
    pub lerp: f32,
}

/// What a connector remembers.
pub struct ConnectorData {
    /// `powered`.
    pub powered: bool,
    /// The plate's reach, 0 to 1.
    pub extension: Chaser,
    /// The feet that take hold when docked, 0 to 1.
    pub feet: Chaser,
    /// `otherConnectorPosition` and `otherConnectorSubLevelId`.
    pub other: Option<(BlockPos, Option<uuid::Uuid>)>,
    pub state: DockingState,
    /// `virtualLock`: held as if the feet had taken hold.
    pub virtual_lock: bool,
    /// `closestPairDistance`: the nearest other connector found this tick.
    pub closest_pair_distance: f64,
    /// The lock's constraint, while the pair locks and once it holds.
    pub smoother: Option<Smoother>,
    /// `DockingConnectorSoloInventory.allowsInsertion`.
    pub docked_inventory: bool,
}

/// `DockingConnectorBattery`: a battery that, docked, is given what its
/// pair receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    pub energy: i32,
    pub capacity: i32,
    pub throughput: i32,
}

impl Battery {
    const fn new(capacity: i32, throughput: i32) -> Self {
        Self {
            energy: 0,
            capacity,
            throughput,
        }
    }

    fn write(&self) -> NbtCompound {
        let mut tag = NbtCompound::new();
        tag.put_int("Energy", self.energy);
        tag
    }

    fn read(&mut self, tag: &NbtCompound) {
        self.energy = tag.get_int("Energy").unwrap_or(0).clamp(0, self.capacity);
    }
}

/// Simulated's `DockingConnectorBlockEntity`.
pub struct DockingConnectorBlockEntity {
    position: BlockPos,
    data: Mutex<ConnectorData>,
    /// `DockingConnectorSoloInventory`: one stack of 64.
    slot: Mutex<ItemStack>,
    /// `DockingConnectorTank`.
    tank: FluidTank,
    battery: Mutex<Battery>,
}

impl DockingConnectorBlockEntity {
    /// A fresh connector at `position`.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        Self {
            position,
            data: Mutex::new(ConnectorData {
                powered: false,
                extension: Chaser::chasing(0.1),
                feet: Chaser::chasing(0.15),
                other: None,
                state: DockingState::Unpowered,
                virtual_lock: false,
                closest_pair_distance: f64::MAX,
                smoother: None,
                docked_inventory: false,
            }),
            slot: Mutex::new(ItemStack::EMPTY.clone()),
            tank: FluidTank::new(TANK_CAPACITY),
            battery: Mutex::new(Battery::new(FE_CAPACITY, FE_THROUGHPUT)),
        }
    }

    /// The connector behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    /// The connector behind `entity`, if it is one, as its own type.
    pub fn own(entity: &Arc<dyn BlockEntity>) -> Option<Arc<Self>> {
        let entity: Arc<dyn BlockEntity> = Arc::clone(entity);
        Arc::downcast::<Self>(entity).ok()
    }

    pub fn lock(&self) -> MutexGuard<'_, ConnectorData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The connector's slot, as `DockingConnectorSoloInventory`.
    pub fn slot(&self) -> MutexGuard<'_, ItemStack> {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The connector's tank, as `DockingConnectorTank`.
    #[must_use]
    pub const fn tank(&self) -> &FluidTank {
        &self.tank
    }

    /// `getOrientation`: the way the connector faces.
    pub fn facing_of(&self, world: &World) -> Option<BlockDirection> {
        facing(world.get_block_state_id(&self.position))
    }

    /// `Vec3.atLowerCornerOf(normal).scale(reach)` from the middle of its
    /// block: `getMagnetPosition` reaches 1.4, `getTipPosition` 1.5.
    fn reach(&self, points: BlockDirection, reach: f64) -> Vector3<f64> {
        self.position.to_centered_f64() + points.to_offset().to_f64() * reach
    }

    /// `getMagnetPosition`: where the pair's force works.
    pub fn magnet_position(&self, points: BlockDirection) -> Vector3<f64> {
        self.reach(points, 1.4)
    }

    /// `getTipPosition`: where the pair's constraint holds.
    pub fn tip_position(&self, points: BlockDirection) -> Vector3<f64> {
        self.reach(points, 1.5)
    }

    /// `setMagneticMoment`: the way it faces, as long as the strength.
    pub fn moment(&self, points: BlockDirection) -> [f32; 3] {
        let step = points.to_offset();
        let length = STRENGTH.sqrt();
        [
            step.x as f32 * length,
            step.y as f32 * length,
            step.z as f32 * length,
        ]
    }

    /// `hasOtherConnector`.
    #[must_use]
    pub fn has_other(&self) -> bool {
        self.lock().other.is_some()
    }

    /// `otherConnectorPosition`.
    #[must_use]
    pub fn other_position(&self) -> Option<BlockPos> {
        self.lock().other.map(|(position, _)| position)
    }

    /// `isExtended`: the plate fully out, and powered.
    #[must_use]
    pub fn is_extended(&self) -> bool {
        let data = self.lock();
        data.extension.value == 1.0 && data.powered
    }

    /// `isRetracted`.
    #[must_use]
    pub fn is_retracted(&self) -> bool {
        self.lock().extension.value == 0.0
    }

    /// `isFeetExtended`.
    #[must_use]
    pub fn feet_extended(&self) -> bool {
        let data = self.lock();
        data.other.is_some() && data.feet.value == 1.0
    }

    /// `isLocked`.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.lock().state == DockingState::Locked
    }

    /// `magnetActive`: an extended connector with no constraint works on
    /// others.
    #[must_use]
    pub fn magnet_active(&self) -> bool {
        self.is_extended() && self.lock().smoother.is_none()
    }

    /// `closestPairDistance`.
    #[must_use]
    pub fn closest_pair_distance(&self) -> f64 {
        self.lock().closest_pair_distance
    }

    /// `getExtensionDistance(0)`: the plate's reach, eased.
    #[must_use]
    pub fn extension_distance(&self) -> f32 {
        let t = self.lock().extension.value;
        t * t * (3.0 - 2.0 * t)
    }

    /// The lock's constraint, while the pair locks and once it holds.
    #[must_use]
    pub fn smoother(&self) -> Option<Smoother> {
        self.lock().smoother
    }

    /// The other connector, if it still stands where this one remembers it.
    pub fn other_connector(&self, world: &Arc<World>) -> Option<Arc<Self>> {
        let position = self.other_position()?;
        Self::own(&world.get_block_entity(&position)?)
    }

    /// `updateSignal`: the neighbours' signal says whether it is powered.
    pub fn update_signal(&self, world: &Arc<World>) -> bool {
        let should =
            crate::block::blocks::redstone::block_receives_redstone_power(world, &self.position);
        let mut data = self.lock();
        let changed = data.powered != should;
        data.powered = should;
        changed
    }

    /// `setDock`: `other` is this connector's pair from now on; `locked`
    /// says the feet have taken hold, and with `smoother` comes the lock's
    /// constraint, which only the connector on a sub-level keeps.
    pub fn set_dock(
        &self,
        world: &Arc<World>,
        other: &Self,
        other_sub_level: Option<uuid::Uuid>,
        locked: bool,
        smoother: Option<Smoother>,
    ) {
        let previous = self.lock().other;
        let pair = (other.position, other_sub_level);
        {
            let mut data = self.lock();
            data.other = Some(pair);
            Self::update_state_in(&mut data);
            if data.state == DockingState::Locking {
                if let Some(smoother) = smoother
                    && data.smoother.is_none()
                {
                    data.smoother = Some(smoother);
                }
                if locked {
                    data.state = DockingState::Locked;
                    data.docked_inventory = true;
                    if let Some(frame) = data.smoother.as_mut() {
                        frame.lerp = 1.0;
                    }
                }
            }
        }
        if locked {
            // The pair's slots act as one, and its tanks: what either is
            // given goes into the other's.
            other.lock().docked_inventory = true;
        }
        if previous != Some(pair) {
            if smoother.is_none() {
                self.remove_constraint();
            }
            self.sync(world);
        }
    }

    /// `unDock`: the pair lets go, on both sides.
    pub fn undock(&self, world: &Arc<World>) {
        if let Some(other) = self.other_connector(world) {
            other.undock_inner(world);
        }
        self.undock_inner(world);
    }

    fn undock_inner(&self, world: &Arc<World>) {
        {
            let mut data = self.lock();
            data.other = None;
            data.closest_pair_distance = f64::MAX;
            data.docked_inventory = false;
            data.state = if data.extension.value == 1.0 && data.powered {
                DockingState::Extended
            } else {
                DockingState::Unpowered
            };
            data.smoother = None;
        };
        self.sync(world);
        let (block, _) = world.get_block_and_state(&self.position);
        world.update_neighbors_at(&self.position, block, None);
    }

    /// `pairTo`: this connector docks to `other` at once, wherever the two
    /// crafts stand.
    pub fn pair_to(self: &Arc<Self>, world: &Arc<World>, other: &Arc<Self>) {
        if other.position == self.position || self.other_position() == Some(other.position) {
            return;
        }
        if let Some(previous) = self.other_connector(world)
            && previous.other_position() == Some(self.position)
        {
            previous.undock_inner(world);
        }
        self.undock_inner(world);
        let (here, there) = {
            let manager = world.lock_sublevels();
            (
                manager
                    .sublevel_at(&self.position)
                    .map(|id| manager.uuid_of(id)),
                manager
                    .sublevel_at(&other.position)
                    .map(|id| manager.uuid_of(id)),
            )
        };
        other.set_dock(world, self, here, true, None);
        self.set_dock(world, other, there, true, None);
    }

    /// `removeConstraint`.
    pub fn remove_constraint(&self) {
        self.lock().smoother = None;
    }

    /// `sendData`.
    pub fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position)
            && let Ok(entity) = Arc::downcast::<Self>(entity)
        {
            let entity: Arc<dyn BlockEntity> = entity;
            world.update_block_entity(&entity);
        }
    }

    /// `updateState`: a powered connector that is fully out looks for a
    /// pair, and holds one it has; unpowered, it has none.
    fn update_state_in(data: &mut ConnectorData) {
        if data.powered {
            if data.state != DockingState::Locked && data.extension.value == 1.0 {
                data.state = if data.other.is_some() {
                    DockingState::Locking
                } else {
                    DockingState::Extended
                };
            }
        } else {
            data.state = DockingState::Unpowered;
        }
    }
}

impl Drop for DockingConnectorBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The connector's slots as its neighbours move stacks with it: one slot
/// alone, the pair's two once docked, and nothing goes in before that.
pub struct ConnectorItems {
    connector: Arc<DockingConnectorBlockEntity>,
    world: Arc<World>,
}

impl DockingConnectorBlockEntity {
    /// `getInventory`: the slot, with its pair's once docked.
    pub fn item_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn ItemHandler> {
        Arc::new(ConnectorItems {
            connector: Arc::clone(self),
            world: Arc::clone(world),
        })
    }

    /// The connector whose slot `slot` is: this one's, or its pair's.
    fn slot_owner(&self, world: &Arc<World>, slot: usize) -> Option<Arc<Self>> {
        if slot == 0 {
            return Self::own(&world.get_block_entity(&self.position)?);
        }
        self.other_connector(world)
    }
}

impl ItemHandler for ConnectorItems {
    fn slots(&self) -> usize {
        usize::from(self.connector.has_other()) + 1
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        self.connector
            .slot_owner(&self.world, slot)
            .map_or_else(|| ItemStack::EMPTY.clone(), |owner| owner.slot().clone())
    }

    /// `DockingConnectorSoloInventory.canInsertItem`: only once docked.
    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        self.connector.lock().docked_inventory
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if stack.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        if !self.connector.lock().docked_inventory {
            return stack.clone();
        }
        let Some(owner) = self.connector.slot_owner(&self.world, slot) else {
            return stack.clone();
        };
        let mut held = owner.slot();
        let limit = stack.get_max_stack_size();
        let accepted = if held.is_empty() {
            limit
        } else if held.are_items_and_components_equal(stack) {
            limit.saturating_sub(held.item_count)
        } else {
            return stack.clone();
        }
        .min(stack.item_count);
        if accepted == 0 {
            return stack.clone();
        }
        if !simulate {
            if held.is_empty() {
                *held = stack.copy_with_count(accepted);
            } else {
                held.item_count += accepted;
            }
        }
        stack.copy_with_count(stack.item_count - accepted)
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        let Some(owner) = self.connector.slot_owner(&self.world, slot) else {
            return ItemStack::EMPTY.clone();
        };
        let mut held = owner.slot();
        let taken = amount.min(held.item_count);
        if taken == 0 {
            return ItemStack::EMPTY.clone();
        }
        let stack = held.copy_with_count(taken);
        if !simulate {
            held.item_count -= taken;
            if held.item_count == 0 {
                *held = ItemStack::EMPTY.clone();
            }
        }
        stack
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }
}

/// The connector's tank as pipes fill and drain it: once docked, what is
/// poured in goes into the pair's tank, as `DockingConnectorTank.insert`.
pub struct ConnectorTank {
    connector: Arc<DockingConnectorBlockEntity>,
    world: Arc<World>,
}

impl DockingConnectorBlockEntity {
    /// The tank, with its pair's once docked.
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        Arc::new(ConnectorTank {
            connector: Arc::clone(self),
            world: Arc::clone(world),
        })
    }
}

impl FluidHandler for ConnectorTank {
    fn tanks(&self) -> usize {
        1
    }

    fn fluid_in_tank(&self, _tank: usize) -> FluidStack {
        self.connector.tank().fluid()
    }

    fn tank_capacity(&self, _tank: usize) -> i32 {
        TANK_CAPACITY
    }

    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        // `canInteract`: only a docked pair's tank takes anything.
        if !self.connector.is_locked() {
            return 0;
        }
        let Some(other) = self.connector.other_connector(&self.world) else {
            return 0;
        };
        other.tank().fill(resource, simulate)
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        self.connector.tank().drain(max_drain, simulate)
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        self.connector.tank().drain_matching(resource, simulate)
    }
}

/// `toggleLock`: the sound of the feet taking hold, or letting go.
pub fn toggle_lock_sound(world: &Arc<World>, first: &BlockPos, second: &BlockPos, locked: bool) {
    let at = (first.to_centered_f64() + second.to_centered_f64()) * 0.5;
    let (name, volume, pitch) = if locked {
        (
            "simulated:block.docking_connector.dock",
            1.0,
            0.9 + 0.3 * rand::random::<f32>(),
        )
    } else {
        ("minecraft:block.netherite_block.fall", 0.25, 0.75)
    };
    play_named_sound(
        world,
        name,
        pumpkin_data::sound::SoundCategory::Blocks,
        &at,
        volume,
        pitch,
        None,
    );
}

impl BlockEntity for DockingConnectorBlockEntity {
    /// `tick` runs for every connector at once from
    /// [`crate::world::sublevel`], where the pairs are made.
    fn tick(&self, _world: &Arc<World>) {}

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_bool("IsPowered", data.powered);
        nbt.put_float("Extension", data.extension.value);
        nbt.put_float("Target", data.extension.target);
        nbt.put_float("Feet", data.feet.value);
        if let Some((position, sub_level)) = data.other {
            let mut tag = NbtCompound::new();
            tag.put_int("X", position.0.x);
            tag.put_int("Y", position.0.y);
            tag.put_int("Z", position.0.z);
            nbt.put_compound("OtherConnector", tag);
            if let Some(sub_level) = sub_level {
                nbt.put_uuid("OtherConnectorSubLevelId", sub_level);
            }
        }
        drop(data);
        // `ContainerSlot.write`.
        let mut inventory = NbtCompound::new();
        inventory.put_int("index", 0);
        let stack = self.slot();
        if !stack.is_empty() {
            let mut item = NbtCompound::new();
            stack.write_item_stack(&mut item);
            inventory.put_compound("item", item);
        }
        drop(stack);
        nbt.put_compound("Inventory", inventory);
        // `SingleTank.write`.
        let fluid = self.tank.fluid();
        let mut tank = NbtCompound::new();
        if !fluid.is_empty() {
            tank.put_long("Amount", i64::from(fluid.amount));
            let mut variant = NbtCompound::new();
            variant.put_string("Fluid", fluid.id);
            tank.put_compound("Variant", variant);
        }
        nbt.put_compound("Tank", tank);
        nbt.put_compound(
            "Battery",
            self.battery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write(),
        );
    }

    /// `read`.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let connector = Self::new(position);
        {
            let mut data = connector.lock();
            data.powered = nbt.get_bool("IsPowered").unwrap_or(false);
            let extension = nbt.get_float("Extension").unwrap_or(0.0);
            let target = nbt.get_float("Target").unwrap_or(0.0);
            data.extension.value = extension;
            data.extension.chase(target);
            data.feet.value = nbt.get_float("Feet").unwrap_or(0.0);
            data.other = nbt
                .get_compound("OtherConnector")
                .and_then(|tag| {
                    Some(BlockPos::new(
                        tag.get_int("X")?,
                        tag.get_int("Y")?,
                        tag.get_int("Z")?,
                    ))
                })
                .map(|position| (position, nbt.get_uuid("OtherConnectorSubLevelId")));
        };
        if let Some(inventory) = nbt.get_compound("Inventory")
            && let Some(stack) = inventory
                .get_compound("item")
                .and_then(ItemStack::read_item_stack)
        {
            *connector.slot() = stack;
        }
        if let Some(tank) = nbt.get_compound("Tank")
            && let Some(variant) = tank.get_compound("Variant")
            && let Some(id) = variant.get_string("Fluid")
        {
            connector.tank.set_fluid(&FluidStack::new(
                id,
                i32::try_from(tank.get_long("Amount").unwrap_or(0)).unwrap_or(0),
            ));
        }
        if let Some(battery) = nbt.get_compound("Battery") {
            connector
                .battery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .read(battery);
        }
        connector
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `onRemove`: the slot's stack drops, and the plate goes with the
    /// connector.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let (stack, powered, points) = {
            let stack = self.slot().clone();
            let data = self.lock();
            (
                stack,
                data.powered,
                facing(world.get_block_state_id(position)),
            )
        };
        if !stack.is_empty() {
            world.drop_stack(position, stack);
        }
        if let Some(points) = points
            && powered
        {
            let plate = position.offset(points.to_offset());
            if Block::from_state_id(world.get_block_state_id(&plate)).name == PAIRED_BLOCK {
                world.set_block_state(&plate, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
            }
        }
        self.remove_constraint();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `DockingConnectorBlock`.
pub struct DockingConnectorBlock;

impl BlockMetadata for DockingConnectorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[BLOCK])
    }
}

impl BlockBehaviour for DockingConnectorBlock {
    /// `getStateForPlacement`: facing the player, away when sneaking, and
    /// powered as the neighbours have it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let nearest = args.player.get_entity().get_entity_facing_order()[0].to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            nearest
        } else {
            nearest.opposite()
        };
        let state = with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing),
        )
        .unwrap_or(args.block.default_state.id);
        let powered = crate::block::blocks::redstone::block_receives_redstone_power(
            args.world,
            args.position,
        );
        set_flag(args.block, state, "powered", powered).unwrap_or(state)
    }

    /// `neighborChanged`.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(connector) = DockingConnectorBlockEntity::own(&entity)
        {
            connector.update_signal(args.world);
            let state = args.world.get_block_state_id(args.position);
            let previously = flag(state, "powered");
            let now = crate::block::blocks::redstone::block_receives_redstone_power(
                args.world,
                args.position,
            );
            if previously != now
                && let Some(next) = set_flag(args.block, state, "powered", now)
            {
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            }
        }
    }

    /// `getAnalogOutputSignal`: 0 retracted, 15 docked, and the nearest
    /// connector's distance in between.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let entity = args.world.get_block_entity(args.position)?;
        let connector = DockingConnectorBlockEntity::of(&entity)?;
        if !connector.is_extended() {
            return Some(0);
        }
        if connector.has_other() {
            return Some(15);
        }
        Some((14.0 - 14.0 * connector.closest_pair_distance() / 4.0).clamp(0.0, 14.0) as u8)
    }
}

/// Simulated's `PairedDockingConnectorBlock`: the plate a connector pushes
/// out, which goes when the connector does.
pub struct PairedDockingConnectorBlock;

impl BlockMetadata for PairedDockingConnectorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[PAIRED_BLOCK])
    }
}

impl BlockBehaviour for PairedDockingConnectorBlock {
    /// `canSurvive` through `updateShape`: the plate stays only in front of
    /// a powered connector facing it.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let Some(points) = facing(args.state_id) else {
            return Block::AIR.default_state.id;
        };
        if args.direction != points {
            return args.state_id;
        }
        let (block, state) = args.world.get_block_and_state(args.neighbor_position);
        let behind = block.name == BLOCK
            && facing(state.id) == Some(points.opposite())
            && flag(state.id, "powered");
        if behind {
            args.state_id
        } else {
            Block::AIR.default_state.id
        }
    }
}
