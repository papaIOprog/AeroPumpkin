//! Create's portable storage interface (items): bridges funnels, chutes,
//! hoppers and arms in the world to a moving contraption's mounted item
//! storage, stalling the contraption while items transfer.
//!
//! Ported from `com.simibubi.create.content.contraptions.actors.psi`
//! (`PortableStorageInterfaceBlock`, `PortableStorageInterfaceBlockEntity`,
//! `PortableItemInterfaceBlockEntity`, `PortableStorageInterfaceMovement`)
//! (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{BlockDirection, BlockId, BlockStateId, FacingExt};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;

use super::entity::{ControlledContraptionEntity, MountedInventory};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{direction_name, set_props};
use crate::mods::create::logistics::inventory::{ItemHandler, can_stack};
use crate::mods::create::wrench;
use crate::world::World;

/// `AllBlocks.PORTABLE_STORAGE_INTERFACE` / `AllBlockEntityTypes.PORTABLE_STORAGE_INTERFACE`.
pub const PORTABLE_STORAGE_INTERFACE: &str = "create:portable_storage_interface";
/// `AllBlocks.PORTABLE_FLUID_INTERFACE` / `AllBlockEntityTypes.PORTABLE_FLUID_INTERFACE`.
pub const PORTABLE_FLUID_INTERFACE: &str = "create:portable_fluid_interface";

/// `PortableStorageInterfaceBlockEntity.ANIMATION`.
pub(super) const ANIMATION: i32 = 4;
/// `CLogistics.psiTimeout` default (60 ticks).
const PSI_TIMEOUT: i32 = 60;

struct PsiState {
    transfer_timer: i32,
    distance: f32,
    powered: bool,
    keep_alive: i32,
    connected_entity_id: Option<i32>,
    connected_storages: Vec<Arc<MountedInventory>>,
}

impl Default for PsiState {
    fn default() -> Self {
        Self {
            transfer_timer: 0,
            distance: 0.0,
            powered: false,
            keep_alive: 0,
            connected_entity_id: None,
            connected_storages: Vec::new(),
        }
    }
}

/// Create's `PortableItemInterfaceBlockEntity`.
pub struct PortableItemInterfaceBlockEntity {
    position: BlockPos,
    state: Mutex<PsiState>,
}

impl PortableItemInterfaceBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(PsiState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let psi = Self::new(position);
        let mut s = psi
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.transfer_timer = nbt.get_int("Timer").unwrap_or(0);
        s.distance = nbt.get_float("Distance").unwrap_or(0.0);
        s.powered = nbt.get_bool("Powered").unwrap_or(false);
        drop(s);
        psi
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    /// `isConnected`: `ANIMATION <= transferTimer <= psiTimeout + ANIMATION`.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        let timer = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transfer_timer;
        (ANIMATION..=PSI_TIMEOUT + ANIMATION).contains(&timer)
    }

    #[must_use]
    pub fn is_powered(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .powered
    }

    #[must_use]
    pub(super) fn transfer_timer(&self) -> i32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transfer_timer
    }

    #[must_use]
    pub(super) fn connected_entity_id(&self) -> Option<i32> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connected_entity_id
    }

    /// `PortableStorageInterfaceBlockEntity.startTransferringTo`.
    pub(super) fn start_transferring_to(
        &self,
        world: &Arc<World>,
        entity_id: i32,
        storages: Vec<Arc<MountedInventory>>,
        distance: f32,
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.connected_entity_id == Some(entity_id) {
            return;
        }
        s.connected_entity_id = Some(entity_id);
        s.connected_storages = storages;
        s.distance = distance.min(2.0);
        s.transfer_timer = 6 + ANIMATION * 2;
        s.keep_alive = 2;
        drop(s);
        self.sync(world);
        world.update_neighbors(&self.position, None);
    }

    /// `PortableStorageInterfaceBlockEntity.stopTransferring`.
    pub(super) fn stop_transferring(&self, world: &Arc<World>) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = s.connected_entity_id.is_some() || s.transfer_timer > 0;
        s.connected_entity_id = None;
        s.connected_storages.clear();
        s.transfer_timer = 0;
        drop(s);
        if was {
            self.sync(world);
            world.update_neighbors(&self.position, None);
        }
    }

    /// Refreshed every tick by the moving PSI actor (`keepAlive = 2`).
    pub(super) fn keep_alive(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keep_alive = 2;
    }

    /// `onContentTransferred`: resets the timeout window after an item moves.
    fn on_content_transferred(&self, world: &Arc<World>) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.transfer_timer = PSI_TIMEOUT + ANIMATION;
        drop(s);
        self.sync(world);
    }

    /// Updates redstone powered state; unpowering immediately refreshes nearby
    /// contraptions (`notifyContraptions`).
    fn update_powered(&self, world: &Arc<World>) {
        let powered = block_receives_redstone_power(world, &self.position);
        let prev = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = s.powered;
            s.powered = powered;
            prev
        };
        if powered {
            self.stop_transferring(world);
        } else if prev {
            self.sync(world);
            notify_contraptions(world, self.position);
        }
    }

    /// Wraps this PSI's currently connected contraption storage as an
    /// `ItemHandler` for funnels, chutes, hoppers and arms.
    #[must_use]
    pub fn item_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn ItemHandler> {
        Arc::new(PsiItemHandler {
            psi: Arc::clone(self),
            world: Arc::clone(world),
        })
    }
}

/// `InterfaceItemHandler`: exposes all mounted inventories of the connected
/// contraption while `canTransfer()` is true.
struct PsiItemHandler {
    psi: Arc<PortableItemInterfaceBlockEntity>,
    world: Arc<World>,
}

impl PsiItemHandler {
    fn live_storages(&self) -> Option<Vec<Arc<MountedInventory>>> {
        let (entity_id, timer, storages) = {
            let s = self
                .psi
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                s.connected_entity_id,
                s.transfer_timer,
                s.connected_storages.clone(),
            )
        };
        let entity_id = entity_id?;
        if self.world.get_entity_by_id(entity_id).is_none() {
            self.psi.stop_transferring(&self.world);
            return None;
        }
        if !(ANIMATION..=PSI_TIMEOUT + ANIMATION).contains(&timer) {
            return None;
        }
        Some(storages)
    }

    fn locate(
        storages: &[Arc<MountedInventory>],
        mut slot: usize,
    ) -> Option<(&Arc<MountedInventory>, usize)> {
        for inv in storages {
            let size = inv.size();
            if slot < size {
                return Some((inv, slot));
            }
            slot -= size;
        }
        None
    }
}

impl ItemHandler for PsiItemHandler {
    fn slots(&self) -> usize {
        self.live_storages()
            .map_or(0, |s| s.iter().map(|inv| inv.size()).sum())
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        let Some(storages) = self.live_storages() else {
            return ItemStack::EMPTY.clone();
        };
        Self::locate(&storages, slot).map_or_else(
            || ItemStack::EMPTY.clone(),
            |(inv, local)| inv.get_stack(local),
        )
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if stack.is_empty() {
            return stack.clone();
        }
        let Some(storages) = self.live_storages() else {
            return stack.clone();
        };
        let Some((inv, local)) = Self::locate(&storages, slot) else {
            return stack.clone();
        };
        let existing = inv.get_stack(local);
        let max = stack.get_max_stack_size();
        let inserted = if existing.is_empty() {
            let moved = stack.item_count.min(max);
            if !simulate && moved > 0 {
                inv.set_stack(local, stack.copy_with_count(moved));
            }
            moved
        } else if can_stack(&existing, stack) {
            let space = max.saturating_sub(existing.item_count);
            let moved = space.min(stack.item_count);
            if !simulate && moved > 0 {
                let mut updated = existing;
                updated.increment(moved);
                inv.set_stack(local, updated);
            }
            moved
        } else {
            0
        };
        if !simulate && inserted > 0 {
            self.psi.on_content_transferred(&self.world);
        }
        let rem = stack.item_count - inserted;
        if rem == 0 {
            ItemStack::EMPTY.clone()
        } else {
            stack.copy_with_count(rem)
        }
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let Some(storages) = self.live_storages() else {
            return ItemStack::EMPTY.clone();
        };
        let Some((inv, local)) = Self::locate(&storages, slot) else {
            return ItemStack::EMPTY.clone();
        };
        let existing = inv.get_stack(local);
        if existing.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let take = amount.min(existing.item_count);
        if simulate {
            return existing.copy_with_count(take);
        }
        let removed = inv.remove_stack_specific(local, take);
        if !removed.is_empty() {
            self.psi.on_content_transferred(&self.world);
        }
        removed
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl BlockEntity for PortableItemInterfaceBlockEntity {
    fn resource_location(&self) -> &'static str {
        PORTABLE_STORAGE_INTERFACE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let (was_connected, action) = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_connected = (ANIMATION..=PSI_TIMEOUT + ANIMATION).contains(&s.transfer_timer);
            let mut action = TickAction::None;
            if s.keep_alive > 0 {
                s.keep_alive -= 1;
                if s.keep_alive == 0 {
                    s.connected_entity_id = None;
                    s.connected_storages.clear();
                    s.transfer_timer = ANIMATION - 1;
                    action = TickAction::SyncAndNotify;
                }
            }
            if matches!(action, TickAction::None) {
                s.transfer_timer = s.transfer_timer.min(ANIMATION * 2 + PSI_TIMEOUT);
                if s.transfer_timer > ANIMATION || (s.transfer_timer > 0 && s.keep_alive == 0) {
                    s.transfer_timer -= 1;
                    if s.transfer_timer == ANIMATION - 1 {
                        action = TickAction::Sync;
                    }
                }
                if (s.transfer_timer <= 0 || s.powered)
                    && (s.connected_entity_id.is_some() || s.transfer_timer > 0)
                {
                    s.connected_entity_id = None;
                    s.connected_storages.clear();
                    s.transfer_timer = 0;
                    action = TickAction::SyncAndNotify;
                }
            }
            let now_connected = (ANIMATION..=PSI_TIMEOUT + ANIMATION).contains(&s.transfer_timer);
            if was_connected != now_connected && matches!(action, TickAction::None) {
                action = TickAction::Notify;
            }
            (was_connected, action)
        };
        let _ = was_connected;
        match action {
            TickAction::None => {}
            TickAction::Sync => self.sync(world),
            TickAction::Notify => world.update_neighbors(&self.position, None),
            TickAction::SyncAndNotify => {
                self.sync(world);
                world.update_neighbors(&self.position, None);
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("Timer", s.transfer_timer);
        nbt.put_float("Distance", s.distance);
        nbt.put_bool("Powered", s.powered);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

enum TickAction {
    None,
    Sync,
    Notify,
    SyncAndNotify,
}

fn notify_contraptions(world: &Arc<World>, pos: BlockPos) {
    let search = BoundingBox::from_block(&pos).expand_all(3.0);
    for entity in world.get_entities_at_box(&search) {
        if let Some(contraption) = entity
            .cast_any()
            .downcast_ref::<ControlledContraptionEntity>()
        {
            contraption.refresh_psis(world);
        }
    }
}

/// Returns the `PortableItemInterfaceBlockEntity` at `pos`, if present.
#[must_use]
pub fn psi_at(world: &World, pos: &BlockPos) -> Option<Arc<PortableItemInterfaceBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `PortableStorageInterfaceBlock` (`create:portable_storage_interface`).
pub struct PortableStorageInterfaceBlock;

impl BlockMetadata for PortableStorageInterfaceBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PORTABLE_STORAGE_INTERFACE])
    }
}

impl BlockBehaviour for PortableStorageInterfaceBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut dir = args.player.get_entity().get_facing().to_block_direction();
        if args.player.get_entity().is_sneaking() {
            dir = dir.opposite();
        }
        let facing = dir.opposite();
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PortableItemInterfaceBlockEntity::new(
                    *args.position,
                )));
        }
        if let Some(psi) = psi_at(args.world, args.position) {
            psi.update_powered(args.world);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(psi) = psi_at(args.world, args.position) {
            psi.update_powered(args.world);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block =
            pumpkin_data::Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(psi) = psi_at(args.world, args.position)
        {
            psi.stop_transferring(args.world);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let connected = psi_at(args.world, args.position).is_some_and(|p| p.is_connected());
        Some(if connected { 15 } else { 0 })
    }
}

/// `PortableStorageInterfaceMovement.findInterface`: searches `pos` and
/// `pos + facing` for an unpowered stationary item PSI facing `facing.opposite()`.
pub(super) fn find_interface(
    world: &Arc<World>,
    pos: BlockPos,
    actor_pos: pumpkin_util::math::vector3::Vector3<f64>,
    facing: BlockDirection,
    entity_id: i32,
    storages: &[Arc<MountedInventory>],
) -> Option<BlockPos> {
    for dist in 0..=1 {
        let check = pos.offset(facing.to_offset() * dist);
        let (block, state) = world.get_block_and_state(&check);
        if block.name != PORTABLE_STORAGE_INTERFACE {
            continue;
        }
        if super::facing_of(state.id) != Some(facing.opposite()) {
            continue;
        }
        let Some(psi) = psi_at(world, &check) else {
            continue;
        };
        if psi.is_powered() {
            continue;
        }
        let center = check.to_centered_f64();
        let diff = center - actor_pos;
        let axis_vec = facing.to_offset().to_f64();
        let proj = (diff.x * axis_vec.x + diff.y * axis_vec.y + diff.z * axis_vec.z).abs();
        let distance = (proj + 1.85 - 1.0) as f32;
        psi.start_transferring_to(world, entity_id, storages.to_vec(), distance);
        return Some(check);
    }
    None
}

/// `PortableStorageInterfaceMovement.tick`: maintains `keepAlive`, stalls on
/// closest approach, and releases stall once `transferTimer <= ANIMATION`.
#[expect(clippy::too_many_arguments)]
pub(super) fn tick_actor(
    world: &Arc<World>,
    entity_id: i32,
    actor_pos: pumpkin_util::math::vector3::Vector3<f64>,
    motion: pumpkin_util::math::vector3::Vector3<f64>,
    facing: BlockDirection,
    storages: &[Arc<MountedInventory>],
    working_pos: &mut Option<BlockPos>,
    stall: &mut bool,
) {
    let Some(target_pos) = *working_pos else {
        *stall = false;
        return;
    };
    let (block, state) = world.get_block_and_state(&target_pos);
    let Some(psi) = (block.name == PORTABLE_STORAGE_INTERFACE
        && super::facing_of(state.id) == Some(facing.opposite()))
    .then(|| psi_at(world, &target_pos))
    .flatten() else {
        *working_pos = None;
        *stall = false;
        return;
    };
    if psi.is_powered() {
        *working_pos = None;
        *stall = false;
        return;
    }
    if psi.connected_entity_id().is_none() {
        let center = target_pos.to_centered_f64();
        let diff = center - actor_pos;
        let axis_vec = facing.to_offset().to_f64();
        let proj = (diff.x * axis_vec.x + diff.y * axis_vec.y + diff.z * axis_vec.z).abs();
        psi.start_transferring_to(world, entity_id, storages.to_vec(), (proj + 0.85) as f32);
    }
    if !*stall {
        let target = target_pos.to_centered_f64();
        let dist_now = actor_pos.squared_distance_to_vec(&target);
        let dist_next = (actor_pos + motion).squared_distance_to_vec(&target);
        if dist_now <= dist_next {
            *stall = true;
        }
    }
    psi.keep_alive();
    if psi.transfer_timer() <= ANIMATION {
        *stall = false;
        *working_pos = None;
    }
}

/// Disconnects any active stationary PSI referenced by `working_pos`.
pub(super) fn cancel_actor(world: &Arc<World>, working_pos: &mut Option<BlockPos>) {
    if let Some(pos) = working_pos.take() {
        if let Some(psi) = psi_at(world, &pos) {
            psi.stop_transferring(world);
        } else if let Some(pfi) = pfi_at(world, &pos) {
            pfi.stop_transferring(world);
        }
    }
}

// ---------------------------------------------------------------------------
// Portable Fluid Interface (`create:portable_fluid_interface`)
// ---------------------------------------------------------------------------

use crate::mods::create::fluids::{FluidHandler, FluidStack, FluidTank};

struct PfiState {
    transfer_timer: i32,
    distance: f32,
    powered: bool,
    keep_alive: i32,
    connected_entity_id: Option<i32>,
    connected_tanks: Vec<Arc<FluidTank>>,
}

impl Default for PfiState {
    fn default() -> Self {
        Self {
            transfer_timer: 0,
            distance: 0.0,
            powered: false,
            keep_alive: 0,
            connected_entity_id: None,
            connected_tanks: Vec::new(),
        }
    }
}

/// Create's `PortableFluidInterfaceBlockEntity`.
pub struct PortableFluidInterfaceBlockEntity {
    position: BlockPos,
    state: Mutex<PfiState>,
}

impl PortableFluidInterfaceBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(PfiState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.transfer_timer = nbt.get_int("Timer").unwrap_or(0);
        s.distance = nbt.get_float("Distance").unwrap_or(0.0);
        s.powered = nbt.get_bool("Powered").unwrap_or(false);
        drop(s);
        be
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        let timer = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transfer_timer;
        (ANIMATION..=PSI_TIMEOUT + ANIMATION).contains(&timer)
    }

    #[must_use]
    pub fn is_powered(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .powered
    }

    pub(super) fn start_transferring_to(
        &self,
        world: &Arc<World>,
        entity_id: i32,
        tanks: Vec<Arc<FluidTank>>,
        distance: f32,
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.connected_entity_id == Some(entity_id) {
            return;
        }
        s.connected_entity_id = Some(entity_id);
        s.connected_tanks = tanks;
        s.distance = distance.min(2.0);
        s.transfer_timer = 6 + ANIMATION * 2;
        s.keep_alive = 2;
        drop(s);
        self.sync(world);
        world.update_neighbors(&self.position, None);
    }

    pub(super) fn stop_transferring(&self, world: &Arc<World>) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = s.connected_entity_id.is_some() || s.transfer_timer > 0;
        s.connected_entity_id = None;
        s.connected_tanks.clear();
        s.transfer_timer = 0;
        drop(s);
        if was {
            self.sync(world);
            world.update_neighbors(&self.position, None);
        }
    }

    pub(super) fn keep_alive(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keep_alive = 2;
    }

    pub(super) fn transfer_timer(&self) -> i32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transfer_timer
    }

    fn on_content_transferred(&self, world: &Arc<World>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .transfer_timer = PSI_TIMEOUT + ANIMATION;
        self.sync(world);
    }

    fn update_powered(&self, world: &Arc<World>) {
        let powered = block_receives_redstone_power(world, &self.position);
        let prev = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let p = s.powered;
            s.powered = powered;
            p
        };
        if powered {
            self.stop_transferring(world);
        } else if prev {
            self.sync(world);
            notify_contraptions(world, self.position);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    #[must_use]
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        Arc::new(PfiFluidHandler {
            pfi: Arc::clone(self),
            world: Arc::clone(world),
        })
    }
}

struct PfiFluidHandler {
    pfi: Arc<PortableFluidInterfaceBlockEntity>,
    world: Arc<World>,
}

impl PfiFluidHandler {
    fn live_tanks(&self) -> Option<Vec<Arc<FluidTank>>> {
        let s = self
            .pfi
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = s.connected_entity_id?;
        let connected = (ANIMATION..=PSI_TIMEOUT + ANIMATION).contains(&s.transfer_timer);
        let tanks = s.connected_tanks.clone();
        drop(s);
        if self.world.get_entity_by_id(id).is_none() {
            self.pfi.stop_transferring(&self.world);
            return None;
        }
        connected.then_some(tanks)
    }
}

impl FluidHandler for PfiFluidHandler {
    fn tanks(&self) -> usize {
        self.live_tanks().map_or(0, |t| t.len())
    }

    fn fluid_in_tank(&self, tank: usize) -> FluidStack {
        self.live_tanks()
            .and_then(|t| t.get(tank).map(|tk| tk.fluid()))
            .unwrap_or(FluidStack::EMPTY)
    }

    fn tank_capacity(&self, tank: usize) -> i32 {
        self.live_tanks()
            .and_then(|t| t.get(tank).map(|tk| tk.capacity()))
            .unwrap_or(0)
    }

    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        let Some(tanks) = self.live_tanks() else {
            return 0;
        };
        for tank in tanks {
            let filled = tank.fill(resource, simulate);
            if filled > 0 {
                if !simulate {
                    self.pfi.on_content_transferred(&self.world);
                }
                return filled;
            }
        }
        0
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        let Some(tanks) = self.live_tanks() else {
            return FluidStack::EMPTY;
        };
        for tank in tanks {
            let out = tank.drain(max_drain, simulate);
            if !out.is_empty() {
                if !simulate {
                    self.pfi.on_content_transferred(&self.world);
                }
                return out;
            }
        }
        FluidStack::EMPTY
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        let Some(tanks) = self.live_tanks() else {
            return FluidStack::EMPTY;
        };
        for tank in tanks {
            let out = tank.drain_matching(resource, simulate);
            if !out.is_empty() {
                if !simulate {
                    self.pfi.on_content_transferred(&self.world);
                }
                return out;
            }
        }
        FluidStack::EMPTY
    }
}

impl BlockEntity for PortableFluidInterfaceBlockEntity {
    fn resource_location(&self) -> &'static str {
        PORTABLE_FLUID_INTERFACE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let action = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut action = TickAction::None;
            if s.keep_alive > 0 {
                s.keep_alive -= 1;
                if s.keep_alive == 0 {
                    s.connected_entity_id = None;
                    s.connected_tanks.clear();
                    s.transfer_timer = ANIMATION - 1;
                    action = TickAction::SyncAndNotify;
                }
            }
            if matches!(action, TickAction::None) {
                s.transfer_timer = s.transfer_timer.min(ANIMATION * 2 + PSI_TIMEOUT);
                if s.transfer_timer > ANIMATION || (s.transfer_timer > 0 && s.keep_alive == 0) {
                    s.transfer_timer -= 1;
                    if s.transfer_timer == ANIMATION - 1 {
                        action = TickAction::Sync;
                    }
                }
                if (s.transfer_timer <= 0 || s.powered)
                    && (s.connected_entity_id.is_some() || s.transfer_timer > 0)
                {
                    s.connected_entity_id = None;
                    s.connected_tanks.clear();
                    s.transfer_timer = 0;
                    action = TickAction::SyncAndNotify;
                }
            }
            action
        };
        match action {
            TickAction::None => {}
            TickAction::Sync => self.sync(world),
            TickAction::Notify => world.update_neighbors(&self.position, None),
            TickAction::SyncAndNotify => {
                self.sync(world);
                world.update_neighbors(&self.position, None);
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("Timer", s.transfer_timer);
        nbt.put_float("Distance", s.distance);
        nbt.put_bool("Powered", s.powered);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn pfi_at(world: &World, pos: &BlockPos) -> Option<Arc<PortableFluidInterfaceBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `PortableStorageInterfaceBlock.forFluids` (`create:portable_fluid_interface`).
pub struct PortableFluidInterfaceBlock;

impl BlockMetadata for PortableFluidInterfaceBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[PORTABLE_FLUID_INTERFACE])
    }
}

impl BlockBehaviour for PortableFluidInterfaceBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut dir = args.player.get_entity().get_facing().to_block_direction();
        if args.player.get_entity().is_sneaking() {
            dir = dir.opposite();
        }
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(dir.opposite()))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PortableFluidInterfaceBlockEntity::new(
                    *args.position,
                )));
        }
        if let Some(pfi) = pfi_at(args.world, args.position) {
            pfi.update_powered(args.world);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(pfi) = pfi_at(args.world, args.position) {
            pfi.update_powered(args.world);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block =
            pumpkin_data::Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(pfi) = pfi_at(args.world, args.position)
        {
            pfi.stop_transferring(args.world);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let connected = pfi_at(args.world, args.position).is_some_and(|p| p.is_connected());
        Some(if connected { 15 } else { 0 })
    }
}

pub(super) fn find_fluid_interface(
    world: &Arc<World>,
    pos: BlockPos,
    actor_pos: pumpkin_util::math::vector3::Vector3<f64>,
    facing: BlockDirection,
    entity_id: i32,
    tanks: &[Arc<FluidTank>],
) -> Option<BlockPos> {
    for dist in 0..=1 {
        let check = pos.offset(facing.to_offset() * dist);
        let (block, state) = world.get_block_and_state(&check);
        if block.name != PORTABLE_FLUID_INTERFACE
            || super::facing_of(state.id) != Some(facing.opposite())
        {
            continue;
        }
        let Some(pfi) = pfi_at(world, &check) else {
            continue;
        };
        if pfi.is_powered() {
            continue;
        }
        let center = check.to_centered_f64();
        let diff = center - actor_pos;
        let axis_vec = facing.to_offset().to_f64();
        let proj = (diff.x * axis_vec.x + diff.y * axis_vec.y + diff.z * axis_vec.z).abs();
        pfi.start_transferring_to(world, entity_id, tanks.to_vec(), (proj + 0.85) as f32);
        return Some(check);
    }
    None
}

#[expect(clippy::too_many_arguments)]
pub(super) fn tick_fluid_actor(
    world: &Arc<World>,
    entity_id: i32,
    actor_pos: pumpkin_util::math::vector3::Vector3<f64>,
    motion: pumpkin_util::math::vector3::Vector3<f64>,
    facing: BlockDirection,
    tanks: &[Arc<FluidTank>],
    working_pos: &mut Option<BlockPos>,
    stall: &mut bool,
) {
    let Some(target_pos) = *working_pos else {
        *stall = false;
        return;
    };
    let (block, state) = world.get_block_and_state(&target_pos);
    let Some(pfi) = (block.name == PORTABLE_FLUID_INTERFACE
        && super::facing_of(state.id) == Some(facing.opposite()))
    .then(|| pfi_at(world, &target_pos))
    .flatten() else {
        *working_pos = None;
        *stall = false;
        return;
    };
    if pfi.is_powered() {
        *working_pos = None;
        *stall = false;
        return;
    }
    if !*stall {
        let target = target_pos.to_centered_f64();
        let dist_now = actor_pos.squared_distance_to_vec(&target);
        let dist_next = (actor_pos + motion).squared_distance_to_vec(&target);
        if dist_now <= dist_next {
            *stall = true;
        }
    }
    let _ = (entity_id, tanks);
    pfi.keep_alive();
    if pfi.transfer_timer() <= ANIMATION {
        *stall = false;
        *working_pos = None;
    }
}
