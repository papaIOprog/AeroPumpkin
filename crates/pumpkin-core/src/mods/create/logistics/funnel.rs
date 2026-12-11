//! Create's funnels (`andesite_funnel`, `brass_funnel`, `andesite_belt_funnel`,
//! `brass_belt_funnel`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.logistics.funnel`.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, Weak};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::Hand;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::{BlockAccessor, BlockFlags};

use super::filter::{self, FilterSnapshot, FilteringBehaviour};
use super::inventory::{self, ExtractionCountMode, VersionedInventoryTracker};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs, NormalUseArgs,
    OnEntityCollisionArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs,
    OnShortInteractArgs, PathComputationType, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::kinetics::belt;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::direction_name;
use crate::net::ClientPlatform;
use crate::world::World;

pub const ANDESITE_FUNNEL: &str = "create:andesite_funnel";
pub const BRASS_FUNNEL: &str = "create:brass_funnel";
pub const ANDESITE_BELT_FUNNEL: &str = "create:andesite_belt_funnel";
pub const BRASS_BELT_FUNNEL: &str = "create:brass_belt_funnel";
pub const FUNNEL_BE: &str = "create:funnel";

/// Create's `AllPackets.FUNNEL_FLAP`: tells nearby clients to play the flap
/// animation and sound on a funnel.
pub const FUNNEL_FLAP: &str = "create:funnel_flap";

/// `CLogistics.defaultExtractionTimer` default (8 ticks).
const DEFAULT_EXTRACTION_TIMER: i32 = 8;

/// Carries a funnel's filter and cooldown across a synchronous block-type
/// swap (`FunnelBlock` <-> `BeltFunnelBlock`) in `World::set_block_state`.
struct StashedFunnel {
    position: BlockPos,
    filter: FilterSnapshot,
    cooldown: i32,
}

thread_local! {
    static STASHED_FUNNEL: RefCell<Option<StashedFunnel>> = const { RefCell::new(None) };
}

/// Whether `stack` is one of Create's funnel items (`FunnelItem`).
///
/// Mirrors `FunnelItem.funnelItemAlwaysPlacesWhenUsed`: right-clicking a
/// container with a funnel in hand places the funnel instead of opening it.
#[must_use]
pub fn is_funnel_item(stack: &ItemStack) -> bool {
    !stack.is_empty()
        && matches!(
            stack.item.namespaced_key().as_ref(),
            ANDESITE_FUNNEL | BRASS_FUNNEL
        )
}

/// `AbstractFunnelBlock.isFunnel`.
#[must_use]
pub fn is_funnel(state: BlockStateId) -> bool {
    matches!(
        Block::from_state_id(state).name,
        ANDESITE_FUNNEL | BRASS_FUNNEL | ANDESITE_BELT_FUNNEL | BRASS_BELT_FUNNEL
    )
}

/// Whether `state` is a regular (non-belt) `FunnelBlock`.
#[must_use]
pub fn is_regular_funnel(state: BlockStateId) -> bool {
    matches!(
        Block::from_state_id(state).name,
        ANDESITE_FUNNEL | BRASS_FUNNEL
    )
}

/// Whether `state` is a `BeltFunnelBlock`.
#[must_use]
pub fn is_belt_funnel(state: BlockStateId) -> bool {
    matches!(
        Block::from_state_id(state).name,
        ANDESITE_BELT_FUNNEL | BRASS_BELT_FUNNEL
    )
}

/// Whether `state` is a brass funnel (regular or belt), which supports filtering.
#[must_use]
pub fn is_brass_funnel(state: BlockStateId) -> bool {
    matches!(
        Block::from_state_id(state).name,
        BRASS_FUNNEL | BRASS_BELT_FUNNEL
    )
}

fn is_same_funnel_material(a: &str, b: &str) -> bool {
    matches!(
        (a, b),
        (
            ANDESITE_FUNNEL | ANDESITE_BELT_FUNNEL,
            ANDESITE_FUNNEL | ANDESITE_BELT_FUNNEL
        ) | (
            BRASS_FUNNEL | BRASS_BELT_FUNNEL,
            BRASS_FUNNEL | BRASS_BELT_FUNNEL
        )
    )
}

/// `AbstractFunnelBlock.getFunnelFacing`.
#[must_use]
pub fn funnel_facing(state: BlockStateId) -> Option<BlockDirection> {
    if !is_funnel(state) {
        return None;
    }
    mods::state_prop(state, "facing").and_then(crate::mods::create::contraption::direction)
}

/// The `shape` property of a `BeltFunnelBlock`, if `state` is one.
#[must_use]
pub fn belt_funnel_shape(state: BlockStateId) -> Option<&'static str> {
    if !is_belt_funnel(state) {
        return None;
    }
    mods::state_prop(state, "shape")
}

/// `FunnelBlockEntity.Mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Invalid,
    Paused,
    Collect,
    PushingToBelt,
    TakingFromBelt,
    Extract,
}

/// Create's `FunnelBlockEntity`.
pub struct FunnelBlockEntity {
    position: BlockPos,
    filtering: FilteringBehaviour,
    tracker: VersionedInventoryTracker,
    cooldown: AtomicI32,
    last_observed: Mutex<Option<Weak<ItemEntity>>>,
    changed: AtomicBool,
}

impl FunnelBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            filtering: FilteringBehaviour::new(),
            tracker: VersionedInventoryTracker::default(),
            cooldown: AtomicI32::new(0),
            last_observed: Mutex::new(None),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let funnel = Self::new(position);
        funnel.filtering.read_nbt(nbt);
        funnel.cooldown.store(
            nbt.get_int("TransferCooldown").unwrap_or(0),
            Ordering::Relaxed,
        );
        funnel
    }

    /// `FunnelBlockEntity.determineCurrentMode`.
    fn determine_mode(&self, world: &Arc<World>) -> Mode {
        let state = world.get_block_state_id(&self.position);
        if !is_funnel(state) {
            return Mode::Invalid;
        }
        if mods::state_prop(state, "powered") == Some("true") {
            return Mode::Paused;
        }
        if is_belt_funnel(state) {
            match belt_funnel_shape(state) {
                Some("pulling") => return Mode::TakingFromBelt,
                Some("pushing") => return Mode::PushingToBelt,
                _ => {}
            }
            if let Some(movement) = belt::movement_facing_at(world, &self.position.down()) {
                return if Some(movement) == funnel_facing(state) {
                    Mode::PushingToBelt
                } else {
                    Mode::TakingFromBelt
                };
            }
            return Mode::Invalid;
        }
        if is_regular_funnel(state) {
            return if mods::state_prop(state, "extracting") == Some("true") {
                Mode::Extract
            } else {
                Mode::Collect
            };
        }
        Mode::Invalid
    }

    /// `supportsAmountOnFilter`.
    fn supports_amount_on_filter(&self, world: &Arc<World>, state: BlockStateId) -> bool {
        let belt_funnel_supports = if is_belt_funnel(state) {
            belt_funnel_shape(state) == Some("pushing")
                || belt::belt_at(world, &self.position.down()).is_some()
        } else {
            false
        };
        let extractor =
            is_regular_funnel(state) && mods::state_prop(state, "extracting") == Some("true");
        belt_funnel_supports || extractor
    }

    /// `getAmountToExtract`.
    pub(in crate::mods::create) fn amount_to_extract(
        &self,
        world: &Arc<World>,
        state: BlockStateId,
    ) -> u8 {
        if !self.supports_amount_on_filter(world, state) {
            return 64;
        }
        if !is_brass_funnel(state) {
            return 1;
        }
        self.filtering.amount_from_filter()
    }

    /// `getModeToExtract`.
    pub(in crate::mods::create) fn mode_to_extract(
        &self,
        world: &Arc<World>,
        state: BlockStateId,
    ) -> ExtractionCountMode {
        if !self.supports_amount_on_filter(world, state) || !is_brass_funnel(state) {
            return ExtractionCountMode::UpTo;
        }
        self.filtering.mode_from_filter()
    }

    /// Whether `stack` passes this funnel's filter (always true for andesite).
    pub(in crate::mods::create) fn accepts(&self, state: BlockStateId, stack: &ItemStack) -> bool {
        !is_brass_funnel(state) || self.filtering.test(stack)
    }

    /// Position of the inventory attached behind this funnel.
    pub(in crate::mods::create) fn target_inventory_pos(
        &self,
        state: BlockStateId,
    ) -> Option<BlockPos> {
        Some(
            self.position
                .offset(funnel_facing(state)?.opposite().to_offset()),
        )
    }

    /// `supportsDirectBeltInput`: upward-facing collecting regular funnels take
    /// items dropped or fed from belts/chutes.
    pub(in crate::mods::create) fn supports_direct_belt_input(&self, world: &Arc<World>) -> bool {
        let state = world.get_block_state_id(&self.position);
        is_regular_funnel(state)
            && mods::state_prop(state, "extracting") != Some("true")
            && funnel_facing(state) == Some(BlockDirection::Up)
    }

    /// `handleDirectBeltInput`: inserts into the inventory beneath an upward
    /// funnel, respecting power and brass filter.
    pub(in crate::mods::create) fn handle_direct_belt_input(
        &self,
        world: &Arc<World>,
        stack: &ItemStack,
        simulate: bool,
    ) -> ItemStack {
        let state = world.get_block_state_id(&self.position);
        if !self.accepts(state, stack) || self.determine_mode(world) == Mode::Paused {
            return stack.clone();
        }
        let Some(inv_pos) = self.target_inventory_pos(state) else {
            return stack.clone();
        };
        let Some(handler) = inventory::handler_at(world, &inv_pos) else {
            return stack.clone();
        };
        inventory::insert_stacked(handler.as_ref(), stack, simulate)
    }

    /// `hasFlap`: horizontal funnels animate a flap on transfer.
    fn has_flap(state: BlockStateId) -> bool {
        funnel_facing(state).is_some_and(|facing| facing.to_axis() != Axis::Y)
    }

    /// `flap`: broadcasts `create:funnel_flap` to players with the channel.
    pub(in crate::mods::create) fn flap(&self, world: &World, inward: bool) {
        let mut body = [0u8; 9];
        body[..8].copy_from_slice(&self.position.as_long().to_be_bytes());
        body[8] = u8::from(inward);
        let packet = CCustomPayload::new(FUNNEL_FLAP, &body);
        let chunk = self.position.chunk_position();
        for player in world.players.load().iter() {
            let player_chunk = player.get_entity().block_pos.load().chunk_position();
            let view = i32::from(player.config.load().view_distance.get()) + 2;
            if (player_chunk.x - chunk.x).abs() > view || (player_chunk.y - chunk.y).abs() > view {
                continue;
            }
            if let ClientPlatform::Java(client) = &*player.client
                && client.has_mod_channel(FUNNEL_FLAP)
                && let Ok(bytes) = client.serialize_packet(&packet)
            {
                client.try_enqueue_packet(bytes);
            }
        }
    }

    fn overflow_scanning_area(&self, facing: BlockDirection) -> BoundingBox {
        let min = Vector3::new(
            f64::from(self.position.0.x),
            f64::from(self.position.0.y)
                - if facing == BlockDirection::Up {
                    0.0
                } else {
                    1.0
                },
            f64::from(self.position.0.z),
        );
        let max = Vector3::new(
            f64::from(self.position.0.x) + 1.0,
            f64::from(self.position.0.y) + 1.0,
            f64::from(self.position.0.z) + 1.0,
        );
        BoundingBox::new(min, max)
    }

    /// `activateExtractor`: pulls from the attached inventory and drops into
    /// the world unless an item entity already blocks the output space.
    fn activate_extractor(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = funnel_facing(state) else {
            return;
        };
        let inv_pos = self.position.offset(facing.opposite().to_offset());
        let Some(handler) = inventory::handler_at(world, &inv_pos) else {
            return;
        };
        if self.tracker.still_waiting(handler.as_ref(), inv_pos) {
            return;
        }

        let area = self.overflow_scanning_area(facing);
        {
            let mut observed = self
                .last_observed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(last) = observed.as_ref().and_then(Weak::upgrade) {
                let base = last.get_entity();
                if base.is_alive() && base.bounding_box.load().intersects(&area) {
                    return;
                }
                *observed = None;
            }
        }

        let amount = self.amount_to_extract(world, state);
        let mode = self.mode_to_extract(world, state);
        let simulated = inventory::extract(
            handler.as_ref(),
            |stack| self.accepts(state, stack),
            mode,
            amount,
            true,
        );
        if simulated.is_empty() {
            self.tracker.await_new_version(handler.as_ref(), inv_pos);
            return;
        }

        for entity in world.get_entities_at_box(&area) {
            if let Ok(item) = Arc::downcast::<ItemEntity>(entity)
                && item.get_entity().is_alive()
            {
                *self
                    .last_observed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(Arc::downgrade(&item));
                return;
            }
        }

        let extracted = inventory::extract(
            handler.as_ref(),
            |stack| self.accepts(state, stack),
            mode,
            amount,
            false,
        );
        if extracted.is_empty() {
            return;
        }

        if Self::has_flap(state) {
            self.flap(world, false);
        }

        let mut output_pos = self.position.to_centered_f64();
        let vertical = facing.to_axis() == Axis::Y;
        let up = facing == BlockDirection::Up;
        let scale = if vertical {
            if up { 0.15 } else { 0.5 }
        } else {
            0.25
        };
        let normal = facing.to_offset();
        output_pos.x += f64::from(normal.x) * scale;
        output_pos.y += f64::from(normal.y) * scale;
        output_pos.z += f64::from(normal.z) * scale;
        if !vertical {
            output_pos.y -= 0.45;
        }
        let motion = if up {
            Vector3::new(0.0, 4.0 / 16.0, 0.0)
        } else {
            Vector3::default()
        };
        if let Some(dropped) = world.drop_stack_at(output_pos, motion, extracted) {
            *self
                .last_observed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(Arc::downgrade(&dropped));
        }

        self.cooldown
            .store(DEFAULT_EXTRACTION_TIMER, Ordering::Relaxed);
    }

    /// `activateExtractingBeltFunnel`: pushes from the attached inventory onto
    /// the belt or depot directly below.
    fn activate_extracting_belt_funnel(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = funnel_facing(state) else {
            return;
        };
        let inv_pos = self.position.offset(facing.opposite().to_offset());
        let Some(handler) = inventory::handler_at(world, &inv_pos) else {
            return;
        };
        if self.tracker.still_waiting(handler.as_ref(), inv_pos) {
            return;
        }

        let Some(input) = belt::direct_input_at(world, &self.position.down()) else {
            return;
        };
        if !belt::can_insert_from_side(&input, world, facing)
            || belt::is_occupied(&input, world, facing)
        {
            return;
        }

        let amount = self.amount_to_extract(world, state);
        let mode = self.mode_to_extract(world, state);
        let mut denied_by_insertion = false;
        let extracted = inventory::extract(
            handler.as_ref(),
            |stack| {
                if !self.accepts(state, stack) {
                    return false;
                }
                let remainder = belt::handle_insertion_stack(&input, world, stack, facing, true);
                if remainder.is_empty() {
                    true
                } else {
                    denied_by_insertion = true;
                    false
                }
            },
            mode,
            amount,
            false,
        );
        if extracted.is_empty() {
            if !denied_by_insertion {
                self.tracker.await_new_version(handler.as_ref(), inv_pos);
            }
            return;
        }

        self.flap(world, false);
        let _ = belt::insert_from_side(&input, world, &extracted, facing);
        self.cooldown
            .store(DEFAULT_EXTRACTION_TIMER, Ordering::Relaxed);
    }

    fn flush(&self, world: &Arc<World>) {
        if self.changed.swap(false, Ordering::Relaxed)
            && let Some(entity) = world.get_block_entity(&self.position)
        {
            world.update_block_entity(&entity);
        }
    }
}

impl BlockEntity for FunnelBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.flush(world);
        let mode = self.determine_mode(world);
        if mode == Mode::Paused {
            self.cooldown.store(0, Ordering::Relaxed);
            return;
        }
        if mode == Mode::TakingFromBelt {
            return;
        }
        let cooldown = self.cooldown.load(Ordering::Relaxed);
        if cooldown > 0 {
            self.cooldown.store(cooldown - 1, Ordering::Relaxed);
            return;
        }
        match mode {
            Mode::PushingToBelt => self.activate_extracting_belt_funnel(world),
            Mode::Extract => self.activate_extractor(world),
            _ => {}
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.filtering.write_nbt(nbt);
        nbt.put_int("TransferCooldown", self.cooldown.load(Ordering::Relaxed));
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        FUNNEL_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let new_state = world.get_block_state_id(position);
        if is_funnel(new_state) {
            // Converting between FunnelBlock and BeltFunnelBlock preserves the
            // filter and cooldown instead of dropping the filter item.
            STASHED_FUNNEL.with(|slot| {
                *slot.borrow_mut() = Some(StashedFunnel {
                    position: *position,
                    filter: self.filtering.snapshot(),
                    cooldown: self.cooldown.load(Ordering::Relaxed),
                });
            });
            return;
        }
        self.filtering.destroy(world, position);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Restores a stashed funnel's filter and cooldown after a `Funnel` <-> `BeltFunnel`
/// block swap at `position`.
fn restore_stashed(world: &Arc<World>, position: &BlockPos, old_state: BlockStateId) {
    let stashed = STASHED_FUNNEL.with(|slot| slot.borrow_mut().take());
    let Some(stashed) = stashed else {
        return;
    };
    let old_name = Block::from_state_id(old_state).name;
    let new_name = world.get_block(position).name;
    if stashed.position == *position
        && is_same_funnel_material(old_name, new_name)
        && let Some(funnel) = funnel_at(world, position)
    {
        funnel.filtering.restore(stashed.filter);
        funnel.cooldown.store(stashed.cooldown, Ordering::Relaxed);
        funnel.changed.store(true, Ordering::Relaxed);
        funnel.flush(world);
    }
}

/// The funnel block entity at `position`.
#[must_use]
pub fn funnel_at(world: &World, position: &BlockPos) -> Option<Arc<FunnelBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// Downcasts a block entity to `FunnelBlockEntity`.
#[must_use]
pub fn as_funnel(entity: &Arc<dyn BlockEntity>) -> Option<Arc<FunnelBlockEntity>> {
    inventory::downcast_block_entity(entity)
}

/// `AbstractFunnelBlock.tryInsert`: puts `to_insert` into the inventory behind
/// the funnel at `position`, checking its filter and flapping inward on transfer.
#[must_use]
pub fn try_insert(
    world: &Arc<World>,
    position: &BlockPos,
    to_insert: &ItemStack,
    simulate: bool,
) -> ItemStack {
    let state = world.get_block_state_id(position);
    let Some(funnel) = funnel_at(world, position) else {
        return to_insert.clone();
    };
    if !funnel.accepts(state, to_insert) {
        return to_insert.clone();
    }
    let Some(inv_pos) = funnel.target_inventory_pos(state) else {
        return to_insert.clone();
    };
    let Some(handler) = inventory::handler_at(world, &inv_pos) else {
        return to_insert.clone();
    };
    let remainder = inventory::insert_stacked(handler.as_ref(), to_insert, simulate);
    if !simulate
        && remainder.item_count != to_insert.item_count
        && FunnelBlockEntity::has_flap(state)
    {
        funnel.flap(world, true);
    }
    remainder
}

/// `DirectBeltInputBehaviour.tryExportingToBeltFunnel`: exports a stack from
/// `below_pos` into a pulling belt funnel standing above it.
///
/// Returns `None` when no eligible pulling belt funnel stands there.
#[must_use]
pub fn try_exporting_to_belt_funnel(
    world: &Arc<World>,
    below_pos: &BlockPos,
    stack: &ItemStack,
    side: Option<BlockDirection>,
    simulate: bool,
) -> Option<ItemStack> {
    let funnel_pos = below_pos.up();
    let funnel_state = world.get_block_state_id(&funnel_pos);
    if !is_belt_funnel(funnel_state) {
        return None;
    }
    if belt_funnel_shape(funnel_state) != Some("pulling") {
        return None;
    }
    if let Some(side) = side
        && funnel_facing(funnel_state) != Some(side)
    {
        return None;
    }
    if mods::state_prop(funnel_state, "powered") == Some("true") {
        return None;
    }
    funnel_at(world, &funnel_pos)?;
    Some(try_insert(world, &funnel_pos, stack, simulate))
}

/// `BeltFunnelBlock.isOnValidBelt`: whether `pos` stands on a horizontal belt
/// or a depot (anything whose `DirectBeltInputBehaviour` supports belt funnels).
#[must_use]
pub fn is_on_valid_belt(world: &World, pos: &BlockPos) -> bool {
    let below = pos.down();
    let below_state = world.get_block_state_id(&below);
    if Block::from_state_id(below_state).name == "create:belt" {
        return belt::can_transport(below_state);
    }
    belt::can_support_belt_funnels(world, &below)
}

/// `BeltFunnelBlock.getShapeForPosition`.
#[must_use]
pub fn shape_for_position(
    world: &World,
    pos: &BlockPos,
    facing: BlockDirection,
    extracting: bool,
) -> &'static str {
    let perpendicular = if extracting { "pushing" } else { "pulling" };
    let below = pos.down();
    let below_state = world.get_block_state_id(&below);
    if Block::from_state_id(below_state).name != "create:belt" {
        return perpendicular;
    }
    let Some(belt_facing) = mods::state_prop(below_state, "horizontal_facing")
        .and_then(crate::mods::create::contraption::direction)
    else {
        return perpendicular;
    };
    if belt_facing.to_axis() == facing.to_axis() {
        "retracted"
    } else {
        perpendicular
    }
}

fn equivalent_belt_funnel_state(
    world: &World,
    pos: &BlockPos,
    state: BlockStateId,
    facing: BlockDirection,
    extracting: bool,
) -> Option<BlockStateId> {
    let belt_name = match Block::from_state_id(state).name {
        ANDESITE_FUNNEL => ANDESITE_BELT_FUNNEL,
        BRASS_FUNNEL => BRASS_BELT_FUNNEL,
        _ => return None,
    };
    let belt_block = Block::from_name(belt_name)?;
    let powered = mods::state_prop(state, "powered").unwrap_or("false");
    let waterlogged = mods::state_prop(state, "waterlogged").unwrap_or("false");
    let shape = shape_for_position(world, pos, facing, extracting);
    Some(set_props(
        belt_block,
        belt_block.default_state.id,
        &[
            ("facing", direction_name(facing)),
            ("powered", powered),
            ("shape", shape),
            ("waterlogged", waterlogged),
        ],
    ))
}

fn equivalent_regular_funnel_state(state: BlockStateId) -> Option<BlockStateId> {
    let regular_name = match Block::from_state_id(state).name {
        ANDESITE_BELT_FUNNEL => ANDESITE_FUNNEL,
        BRASS_BELT_FUNNEL => BRASS_FUNNEL,
        _ => return None,
    };
    let regular_block = Block::from_name(regular_name)?;
    let facing = mods::state_prop(state, "facing").unwrap_or("north");
    let powered = mods::state_prop(state, "powered").unwrap_or("false");
    let waterlogged = mods::state_prop(state, "waterlogged").unwrap_or("false");
    let extracting = bool_str(belt_funnel_shape(state) == Some("pushing"));
    Some(set_props(
        regular_block,
        regular_block.default_state.id,
        &[
            ("facing", facing),
            ("powered", powered),
            ("extracting", extracting),
            ("waterlogged", waterlogged),
        ],
    ))
}

/// `FunnelFilterSlotPositioning`: whether a click on `side` at block-local
/// `cursor_pos` hits the brass funnel's filter box.
#[must_use]
fn filter_slot_hit(state: BlockStateId, side: BlockDirection, cursor_pos: &Vector3<f32>) -> bool {
    if !is_brass_funnel(state) {
        return false;
    }
    let Some(facing) = funnel_facing(state) else {
        return false;
    };
    let offset = if is_belt_funnel(state) {
        match belt_funnel_shape(state) {
            Some("extended") => {
                if side != BlockDirection::Up {
                    return false;
                }
                filter::offset_for_horizontal(facing, 8.0, 15.5, 13.0)
            }
            Some("pulling" | "pushing") => {
                if side != facing {
                    return false;
                }
                filter::offset_for_horizontal(side, 8.0, 12.0, 8.675)
            }
            _ => {
                if side != facing {
                    return false;
                }
                filter::offset_for_horizontal(side, 8.0, 13.0, 7.5)
            }
        }
    } else if facing.to_axis() == Axis::Y {
        if side.to_axis() == Axis::Y {
            return false;
        }
        let vy = if facing == BlockDirection::Down {
            14.0
        } else {
            2.0
        };
        filter::offset_for_horizontal(side, 8.0, vy, 15.5)
    } else {
        if side != facing {
            return false;
        }
        filter::offset_for_horizontal(side, 8.0, 12.2, 8.55)
    };
    offset.is_some_and(|offset| filter::hit_within(cursor_pos, offset))
}

fn try_filter_click(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
    side: BlockDirection,
    cursor_pos: &Vector3<f32>,
    hand: Hand,
    held: &ItemStack,
) -> Option<BlockActionResult> {
    if player.get_entity().is_sneaking() || !player.may_build() || !filter::can_short_interact(held)
    {
        return None;
    }
    let state = world.get_block_state_id(position);
    if !filter_slot_hit(state, side, cursor_pos) {
        return None;
    }
    let funnel = funnel_at(world, position)?;
    let show_count = funnel.supports_amount_on_filter(world, state);
    if funnel.filtering.is_count_visible(show_count) {
        // The client handles the tap/hold via `create:value_settings`.
        return Some(BlockActionResult::Success);
    }
    if funnel
        .filtering
        .on_short_interact(world, position, player, hand)
    {
        funnel.tracker.reset();
        if let Some(entity) = world.get_block_entity(position) {
            world.update_block_entity(&entity);
        }
    }
    Some(BlockActionResult::Success)
}

fn handle_short_interact(args: &OnShortInteractArgs<'_>) -> BlockActionResult {
    let state = args.world.get_block_state_id(args.position);
    if !is_brass_funnel(state) {
        return BlockActionResult::Pass;
    }
    let Some(funnel) = funnel_at(args.world, args.position) else {
        return BlockActionResult::Pass;
    };
    if funnel
        .filtering
        .on_short_interact(args.world, args.position, args.player, args.hand)
    {
        funnel.tracker.reset();
        if let Some(entity) = args.world.get_block_entity(args.position) {
            args.world.update_block_entity(&entity);
        }
        return BlockActionResult::Success;
    }
    BlockActionResult::Pass
}

fn handle_value_settings(args: &SetValueSettingsArgs<'_>) {
    if !is_brass_funnel(args.state) {
        return;
    }
    let Some(funnel) = funnel_at(args.world, args.position) else {
        return;
    };
    if funnel
        .filtering
        .set_value_settings(args.world, args.position, args.settings)
    {
        funnel.tracker.reset();
        if let Some(entity) = args.world.get_block_entity(args.position) {
            args.world.update_block_entity(&entity);
        }
    }
}

fn update_powered_tick(args: &OnScheduledTickArgs<'_>) {
    let state = args.world.get_block_state_id(args.position);
    let powered = mods::state_prop(state, "powered") == Some("true");
    if powered != block_receives_redstone_power(args.world, args.position) {
        args.world.set_block_state(
            args.position,
            set_props(args.block, state, &[("powered", bool_str(!powered))]),
            BlockFlags::NOTIFY_LISTENERS,
        );
    }
}

fn can_survive_funnel(
    block_accessor: &dyn BlockAccessor,
    pos: &BlockPos,
    state: BlockStateId,
) -> bool {
    let Some(facing) = funnel_facing(state) else {
        return true;
    };
    let behind = pos.offset(facing.opposite().to_offset());
    !is_funnel(block_accessor.get_block_state(&behind).id)
}

const fn hand_from_slot(slot: &EquipmentSlot) -> Hand {
    if matches!(slot, EquipmentSlot::OffHand(_)) {
        Hand::Left
    } else {
        Hand::Right
    }
}

/// Create's `AndesiteFunnelBlock` and `BrassFunnelBlock`.
pub struct FunnelBlock;

impl BlockMetadata for FunnelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ANDESITE_FUNNEL, BRASS_FUNNEL])
    }
}

impl BlockBehaviour for FunnelBlock {
    /// `FunnelBlock.getStateForPlacement` + `FunnelItem.getPlacementState`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let powered = block_receives_redstone_power(args.world, args.position);
        let sneaking = args.player.get_entity().is_sneaking();
        let extracting = !sneaking;
        let base = set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("waterlogged", bool_str(args.replacing.water_source())),
                ("powered", bool_str(powered)),
                ("extracting", bool_str(extracting)),
            ],
        );

        let mut chosen = base;
        for looking in args.player.get_entity().get_entity_facing_order() {
            let facing = looking.to_block_direction().opposite();
            let candidate = set_props(args.block, base, &[("facing", direction_name(facing))]);
            if can_survive_funnel(args.world, args.position, candidate) {
                chosen = candidate;
                break;
            }
        }

        if let Some(facing) = funnel_facing(chosen)
            && facing.to_axis() != Axis::Y
            && is_on_valid_belt(args.world, args.position)
            && let Some(belt_state) =
                equivalent_belt_funnel_state(args.world, args.position, chosen, facing, extracting)
        {
            return belt_state;
        }
        chosen
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        can_survive_funnel(args.block_accessor, args.position, args.state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        restore_stashed(args.world, args.position, args.old_state_id);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        update_powered_tick(&args);
    }

    /// `FunnelBlock.updateShape`: converts to a `BeltFunnelBlock` when a valid
    /// belt or depot appears below a horizontal funnel.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.direction != BlockDirection::Down {
            return args.state_id;
        }
        let Some(facing) = funnel_facing(args.state_id) else {
            return args.state_id;
        };
        if facing.to_axis() == Axis::Y || !is_on_valid_belt(args.world, args.position) {
            return args.state_id;
        }
        let extracting = mods::state_prop(args.state_id, "extracting") == Some("true");
        equivalent_belt_funnel_state(args.world, args.position, args.state_id, facing, extracting)
            .unwrap_or(args.state_id)
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(result) = try_filter_click(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            args.hit.cursor_pos,
            Hand::Right,
            ItemStack::EMPTY,
        ) {
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `FunnelBlock.useItemOn`: wrench toggles extracting, filter slot click
    /// sets filter, clicking the funnel's open face inserts the held stack.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if wrench::is_wrench(args.item_stack) {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if args.player.get_entity().is_sneaking() {
                return wrench::sneaked(
                    args.world,
                    args.player,
                    args.block,
                    args.position,
                    args.item_stack,
                );
            }
            let extracting = mods::state_prop(state, "extracting") == Some("true");
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("extracting", bool_str(!extracting))]),
                BlockFlags::NOTIFY_ALL,
            );
            return BlockActionResult::Success;
        }

        let hand = hand_from_slot(args.equipment_slot);
        if let Some(result) = try_filter_click(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            args.hit.cursor_pos,
            hand,
            args.item_stack,
        ) {
            return result;
        }

        let powered = mods::state_prop(state, "powered") == Some("true");
        let extracting = mods::state_prop(state, "extracting") == Some("true");
        let can_insert = !powered && !extracting;
        if is_item(args.item_stack, "create:mechanical_arm") || !can_insert {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if Some(*args.hit.face) == funnel_facing(state) {
            let before = args.item_stack.clone();
            let remainder = try_insert(args.world, args.position, &before, false);
            if !remainder.are_equal(&before) || remainder.item_count != before.item_count {
                let inventory = args.player.inventory();
                let slot_index = match hand {
                    Hand::Right => inventory.get_selected_slot() as usize,
                    Hand::Left => PlayerInventory::OFF_HAND_SLOT,
                };
                args.player.sync_hand_slot(slot_index, remainder.clone());
                inventory.set_stack_in_hand(hand, remainder);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        handle_short_interact(&args)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        handle_value_settings(&args);
    }

    /// `FunnelBlock.entityInside`: an item entity entering the open half of a
    /// collecting funnel goes into the attached inventory.
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        let Some(item) = args.entity.cast_any().downcast_ref::<ItemEntity>() else {
            return;
        };
        let state = args.state.id;
        if mods::state_prop(state, "powered") == Some("true")
            || mods::state_prop(state, "extracting") == Some("true")
        {
            return;
        }
        let Some(facing) = funnel_facing(state) else {
            return;
        };
        let base = args.entity.get_entity();
        if !base.is_alive() {
            return;
        }
        let center = args.position.to_centered_f64();
        let normal = facing.to_offset();
        let open_pos = Vector3::new(
            center.x + f64::from(normal.x) * -0.25,
            center.y + f64::from(normal.y) * -0.25,
            center.z + f64::from(normal.z) * -0.25,
        );
        let entity_pos = base.pos.load();
        let diff = Vector3::new(
            entity_pos.x - open_pos.x,
            entity_pos.y - open_pos.y,
            entity_pos.z - open_pos.z,
        );
        let (projected, positive) = match facing {
            BlockDirection::East => (diff.x, true),
            BlockDirection::West => (diff.x, false),
            BlockDirection::Up => (diff.y, true),
            BlockDirection::Down => (diff.y, false),
            BlockDirection::South => (diff.z, true),
            BlockDirection::North => (diff.z, false),
        };
        if (projected < 0.0) == positive {
            return;
        }

        let mut stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if stack.is_empty() {
            return;
        }
        let before_count = stack.item_count;
        let to_insert = stack.clone();
        let remainder = try_insert(args.world, args.position, &to_insert, false);
        if remainder.is_empty() {
            *stack = ItemStack::EMPTY.clone();
            drop(stack);
            base.remove();
        } else if remainder.item_count < before_count {
            *stack = remainder;
        }
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// Create's `BeltFunnelBlock` (`andesite_belt_funnel`, `brass_belt_funnel`).
pub struct BeltFunnelBlock;

impl BlockMetadata for BeltFunnelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ANDESITE_BELT_FUNNEL, BRASS_BELT_FUNNEL])
    }
}

impl BlockBehaviour for BeltFunnelBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        can_survive_funnel(args.block_accessor, args.position, args.state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        restore_stashed(args.world, args.position, args.old_state_id);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        update_powered_tick(&args);
    }

    /// `BeltFunnelBlock.updateShape`: reverts to a regular `FunnelBlock` if
    /// the belt/depot underneath goes away, or updates its shape otherwise
    /// without undoing wrenched states.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if !is_on_valid_belt(args.world, args.position) {
            return equivalent_regular_funnel_state(args.state_id).unwrap_or(args.state_id);
        }
        let Some(facing) = funnel_facing(args.state_id) else {
            return args.state_id;
        };
        let current = belt_funnel_shape(args.state_id).unwrap_or("retracted");
        let updated = shape_for_position(args.world, args.position, facing, current == "pushing");
        if updated == current
            || (updated == "pushing" && current == "pulling")
            || (updated == "retracted" && current == "extended")
        {
            return args.state_id;
        }
        set_props(args.block, args.state_id, &[("shape", updated)])
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(result) = try_filter_click(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            args.hit.cursor_pos,
            Hand::Right,
            ItemStack::EMPTY,
        ) {
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `BeltFunnelBlock.onWrenched` + filter slot click.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if wrench::is_wrench(args.item_stack) {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if args.player.get_entity().is_sneaking() {
                return wrench::sneaked(
                    args.world,
                    args.player,
                    args.block,
                    args.position,
                    args.item_stack,
                );
            }
            let current = belt_funnel_shape(state).unwrap_or("retracted");
            let next = match current {
                "pulling" => "pushing",
                "pushing" => "pulling",
                "extended" => "retracted",
                "retracted" => {
                    let below = args.world.get_block_state_id(&args.position.down());
                    if Block::from_state_id(below).name == "create:belt"
                        && mods::state_prop(below, "slope") != Some("horizontal")
                    {
                        "retracted"
                    } else {
                        "extended"
                    }
                }
                _ => current,
            };
            if next != current {
                args.world.set_block_state(
                    args.position,
                    set_props(args.block, state, &[("shape", next)]),
                    BlockFlags::NOTIFY_ALL,
                );
            }
            return BlockActionResult::Success;
        }

        let hand = hand_from_slot(args.equipment_slot);
        if let Some(result) = try_filter_click(
            args.world,
            args.position,
            args.player,
            *args.hit.face,
            args.hit.cursor_pos,
            hand,
            args.item_stack,
        ) {
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        handle_short_interact(&args)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        handle_value_settings(&args);
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}
