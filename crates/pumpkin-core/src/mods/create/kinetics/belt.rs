//! Create's belt: a chain of segments turned by the shafts at its ends,
//! carrying what lies on it. `C:` is `com.simibubi.create.content.kinetics.belt`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;

use super::blocks::count_down;
use super::crusher;
use super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnStateReplacedArgs, PathComputationType,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::contraption::{direction_3d, direction_from_3d};
use crate::mods::create::logistics::inventory::{
    self, ExtractionCountMode, ItemHandler, VersionedInventoryTracker,
};
use crate::mods::create::logistics::{chute, depot, funnel};
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::sails::dye_colour;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The block entity type of the belt, as the clients name it.
pub const BELT: &str = "create:belt";
/// The belt's item, `AllItems.BELT_CONNECTOR`.
const CONNECTOR: &str = "create:belt_connector";
/// `CKinetics.maxBeltLength`.
const MAX_LENGTH: i32 = 20;
/// `BeltInventory.SEGMENT_WINDOW`: the room two stacks keep.
const SPACING: f32 = 1.0;
/// `BeltMovementHandler`: an entity has left a flat belt when it was not
/// seen in its block for this many ticks, a sloped one for more.
const OFF_FLAT: i32 = 1;
const OFF_SLOPED: i32 = 3;
/// `AllDataComponents.BELT_FIRST_SHAFT`: the first shaft of the belt being
/// laid. Create keeps it on the held stack, and its client draws the outline
/// to the second shaft from it.
pub const BELT_FIRST_SHAFT: &str = "create:belt_first_shaft";
/// The cooldown `BeltConnectorItem.useOn` puts on the connector after a
/// shaft is taken.
const FIRST_SHAFT_COOLDOWN: i32 = 5;

/// The client's registry id of `create:belt_first_shaft`; `None` for a
/// profile without that component type.
fn belt_first_shaft_type() -> Option<u16> {
    static TYPE: OnceLock<Option<u16>> = OnceLock::new();
    *TYPE.get_or_init(|| mods::data_component_type_id(BELT_FIRST_SHAFT))
}

/// `heldStack.get(AllDataComponents.BELT_FIRST_SHAFT)`.
fn first_shaft_of(item: &ItemStack) -> Option<BlockPos> {
    let NbtTag::IntArray(coords) = item.get_modded_component(belt_first_shaft_type()?)? else {
        return None;
    };
    let [x, y, z] = coords[..] else {
        return None;
    };
    Some(BlockPos(Vector3::new(x, y, z)))
}

fn set_first_shaft(item: &mut ItemStack, at: BlockPos) {
    if let Some(type_id) = belt_first_shaft_type() {
        item.set_modded_component(type_id, NbtTag::IntArray(vec![at.0.x, at.0.y, at.0.z]));
    }
}

fn clear_first_shaft(item: &mut ItemStack) {
    if let Some(type_id) = belt_first_shaft_type() {
        item.remove_modded_component(type_id);
    }
}

/// `BeltSlope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slope {
    Horizontal,
    Upward,
    Downward,
    Vertical,
    Sideways,
}

/// `BeltPart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Start,
    Middle,
    End,
    Pulley,
}

fn slope(state: BlockStateId) -> Slope {
    match mods::state_prop(state, "slope") {
        Some("upward") => Slope::Upward,
        Some("downward") => Slope::Downward,
        Some("vertical") => Slope::Vertical,
        Some("sideways") => Slope::Sideways,
        _ => Slope::Horizontal,
    }
}

fn part(state: BlockStateId) -> Part {
    match mods::state_prop(state, "part") {
        Some("start") => Part::Start,
        Some("end") => Part::End,
        Some("pulley") => Part::Pulley,
        _ => Part::Middle,
    }
}

/// `BeltBlock.canTransportObjects`: a belt carries what lies on it unless
/// it stands on its side or upright.
#[must_use]
pub fn can_transport(state: BlockStateId) -> bool {
    !matches!(slope(state), Slope::Vertical | Slope::Sideways)
}

/// `BeltBlock.getRotationAxis`: upright and sideways belts turn about Y,
/// the others across the way they run.
#[must_use]
pub fn axis(state: BlockStateId) -> Axis {
    if slope(state) == Slope::Sideways {
        Axis::Y
    } else {
        facing(state).map_or(Axis::Y, |direction| {
            direction.clockwise_around(Axis::Y).to_axis()
        })
    }
}

/// `ShaftBlock.isShaft`: the shafts a belt connector takes, between the
/// plain one and its encased variants.
fn is_shaft(block: &Block) -> bool {
    matches!(
        block.name,
        "create:shaft"
            | "create:andesite_encased_shaft"
            | "create:brass_encased_shaft"
            | "create:metal_girder_encased_shaft"
    )
}

fn axis_of(state: BlockStateId) -> Axis {
    match mods::state_prop(state, "axis") {
        Some("x") => Axis::X,
        Some("z") => Axis::Z,
        _ => Axis::Y,
    }
}

const fn axis_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "x",
        Axis::Y => "y",
        Axis::Z => "z",
    }
}

/// Which way a direction points along its axis: 1 or -1.
pub(super) fn axis_step(direction: BlockDirection) -> i32 {
    direction.to_offset().x + direction.to_offset().y + direction.to_offset().z
}

/// The direction on `axis` pointing `positive`.
fn direction_on(axis: Axis, positive: bool) -> BlockDirection {
    BlockDirection::all()
        .into_iter()
        .find(|direction| direction.to_axis() == axis && (axis_step(*direction) > 0) == positive)
        .unwrap_or(BlockDirection::South)
}

/// `Direction.from3DDataValue`.
fn inserted_from_3d(value: i32) -> BlockDirection {
    direction_from_3d(value).unwrap_or(BlockDirection::Down)
}

/// `BeltBlock.nextSegmentPosition`: the segment after, or before, the one
/// at `position`; `None` at an end.
pub fn next_segment_position(
    world: &World,
    position: &BlockPos,
    forward: bool,
) -> Option<BlockPos> {
    let state = world.get_block_state_id(position);
    let direction = facing(state)?;
    let slope = slope(state);
    let part = part(state);
    let offset = if forward { 1 } else { -1 };
    if (part == Part::End && forward) || (part == Part::Start && !forward) {
        return None;
    }
    if slope == Slope::Vertical {
        let up = axis_step(direction) > 0;
        return Some(position.up_height(if up { offset } else { -offset }));
    }
    let next = position.offset(direction.to_offset() * offset);
    Some(match slope {
        Slope::Upward => next.up_height(offset),
        Slope::Downward => next.up_height(-offset),
        _ => next,
    })
}

/// `BeltBlock.getBeltChain`: the segments from the controller on.
pub fn belt_chain(world: &World, controller: &BlockPos) -> Vec<BlockPos> {
    let mut positions = Vec::new();
    let mut current = *controller;
    for _ in 0..1000 {
        if world.get_block(&current).name != "create:belt" {
            break;
        }
        positions.push(current);
        let Some(next) = next_segment_position(world, &current, true) else {
            break;
        };
        current = next;
    }
    positions
}

/// `BeltHelper.getPositionForOffset`: the block `offset` segments along
/// the belt from its controller.
fn position_for_offset(
    controller: BlockPos,
    direction: BlockDirection,
    slope: Slope,
    length: i32,
    offset: i32,
) -> BlockPos {
    let verticality = match slope {
        Slope::Downward => -1,
        Slope::Upward => 1,
        _ => 0,
    };
    controller.offset(Vector3::new(
        offset * direction.to_offset().x,
        offset.clamp(0, length - 1) * verticality,
        offset * direction.to_offset().z,
    ))
}

/// `BeltHelper.getVectorForOffset`: where on the belt `offset` along it
/// is, from the controller's block.
fn vector_for_offset(
    controller: BlockPos,
    direction: BlockDirection,
    slope: Slope,
    length: i32,
    offset: f32,
) -> Vector3<f64> {
    let verticality: f32 = match slope {
        Slope::Downward => -1.0,
        Slope::Upward => 1.0,
        _ => 0.0,
    };
    let vertical = if offset < 0.5 { 0.0 } else { verticality };
    let vertical = vertical * (offset.min(length as f32 - 0.5) - 0.5);
    let horizontal = Vector3::new(
        f64::from(direction.to_offset().x),
        0.0,
        f64::from(direction.to_offset().z),
    ) * f64::from(offset - 0.5);
    controller.to_centered_f64()
        + if slope == Slope::Vertical {
            Vector3::new(0.0, 0.0, 0.0)
        } else {
            horizontal
        }
        + Vector3::new(0.0, f64::from(vertical), 0.0)
}

/// The belt block entity at `position`.
pub(in crate::mods::create) fn belt_at(
    world: &World,
    position: &BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    let entity = world.get_block_entity(position)?;
    as_belt(&entity).is_some().then_some(entity)
}

/// `entity` as a belt's, if it is one.
pub fn as_belt(entity: &Arc<dyn BlockEntity>) -> Option<&BeltBlockEntity> {
    entity.as_any().downcast_ref()
}

/// One stack on a belt: `TransportedItemStack`. A depot holds one too.
#[derive(Clone)]
pub struct TransportedItemStack {
    pub(in crate::mods::create) stack: ItemStack,
    pub(in crate::mods::create) belt_position: f32,
    pub(in crate::mods::create) side_offset: f32,
    pub(in crate::mods::create) angle: i32,
    inserted_at: i32,
    pub(in crate::mods::create) inserted_from: BlockDirection,
    pub(in crate::mods::create) locked: bool,
    locked_externally: bool,
    pub(in crate::mods::create) prev_belt_position: f32,
    pub(in crate::mods::create) prev_side_offset: f32,
    /// `processedBy` / `processingTime`: fan processing preserved on round-trip.
    fan_processing_type: Option<String>,
    fan_processing_time: i32,
    /// Taken by a player or handed on: it goes at the next tick.
    removed: bool,
}

impl TransportedItemStack {
    /// `TransportedItemStack(ItemStack)`: its angle is random, upright
    /// where the item says so.
    pub(in crate::mods::create) fn new(stack: ItemStack) -> Self {
        let upright = mods::item_has_tag(stack.item, "create:upright_on_belt");
        let angle = if upright {
            180
        } else {
            rand::rng().random_range(0..360)
        };
        Self {
            stack,
            belt_position: 0.0,
            side_offset: ((angle as f32) - 180.0) / 1080.0,
            angle,
            inserted_at: 0,
            inserted_from: BlockDirection::Up,
            locked: false,
            locked_externally: false,
            prev_belt_position: 0.0,
            prev_side_offset: ((angle as f32) - 180.0) / 1080.0,
            fan_processing_type: None,
            fan_processing_time: 0,
            removed: false,
        }
    }

    /// `getTargetSideOffset`.
    fn target_side_offset(&self) -> f32 {
        (self.angle as f32 - 180.0) / 1080.0
    }

    /// `TransportedItemStack.getSimilar`, as a processor hands a result on:
    /// the same place on the belt, locked, upright where the item says so.
    pub(in crate::mods::create) fn similar(&self, stack: ItemStack) -> Self {
        let mut copy = self.clone();
        copy.stack = stack;
        copy.locked = true;
        let upright = mods::item_has_tag(copy.stack.item, "create:upright_on_belt");
        copy.angle = if upright {
            180
        } else {
            rand::rng().random_range(0..360)
        };
        copy
    }

    /// `clearFanProcessingData`.
    pub(in crate::mods::create) fn clear_fan_processing(&mut self) {
        self.fan_processing_type = None;
        self.fan_processing_time = 0;
    }

    /// `processedBy`, as the fan processing type's id.
    pub(in crate::mods::create) fn processed_by(&self) -> Option<&str> {
        self.fan_processing_type.as_deref()
    }

    pub(in crate::mods::create) fn set_processed_by(&mut self, kind: Option<String>) {
        self.fan_processing_type = kind;
    }

    pub(in crate::mods::create) const fn processing_time(&self) -> i32 {
        self.fan_processing_time
    }

    pub(in crate::mods::create) const fn set_processing_time(&mut self, time: i32) {
        self.fan_processing_time = time;
    }

    /// `serializeNBT`.
    pub(in crate::mods::create) fn nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        let mut item = NbtCompound::new();
        if !self.stack.is_empty() {
            self.stack.write_item_stack(&mut item);
        }
        nbt.put_compound("Item", item);
        nbt.put_float("Pos", self.belt_position);
        nbt.put_float("PrevPos", self.prev_belt_position);
        nbt.put_float("Offset", self.side_offset);
        nbt.put_float("PrevOffset", self.prev_side_offset);
        nbt.put_int("InSegment", self.inserted_at);
        nbt.put_int("Angle", self.angle);
        nbt.put_int("InDirection", direction_3d(self.inserted_from));
        if let Some(kind) = &self.fan_processing_type {
            nbt.put_string("FanProcessingType", kind.clone());
            nbt.put_int("FanProcessingTime", self.fan_processing_time);
        }
        if self.locked {
            nbt.put_bool("Locked", true);
        }
        if self.locked_externally {
            nbt.put_bool("LockedExternally", true);
        }
        nbt
    }

    /// `read`.
    pub(in crate::mods::create) fn from_nbt(nbt: &NbtCompound) -> Option<Self> {
        let item_nbt = nbt.get_compound("Item")?;
        let stack =
            ItemStack::read_item_stack(item_nbt).unwrap_or_else(|| ItemStack::EMPTY.clone());
        let mut item = Self::new(stack);
        item.belt_position = nbt.get_float("Pos").unwrap_or(0.0);
        item.prev_belt_position = nbt.get_float("PrevPos").unwrap_or(0.0);
        item.side_offset = nbt.get_float("Offset").unwrap_or(0.0);
        item.prev_side_offset = nbt.get_float("PrevOffset").unwrap_or(0.0);
        item.inserted_at = nbt.get_int("InSegment").unwrap_or(0);
        item.angle = nbt.get_int("Angle").unwrap_or(0);
        item.inserted_from = inserted_from_3d(nbt.get_int("InDirection").unwrap_or(0));
        if let Some(kind) = nbt.get_string("FanProcessingType") {
            item.fan_processing_type = Some(kind.to_owned());
            item.fan_processing_time = nbt.get_int("FanProcessingTime").unwrap_or(0);
        }
        item.locked = nbt.get_bool("Locked").unwrap_or(false);
        item.locked_externally = nbt.get_bool("LockedExternally").unwrap_or(false);
        Some(item)
    }
}

/// `BeltInventory.Ending`, with its margin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Eject,
    Insert,
    Blocked,
}

impl Ending {
    const fn margin(self) -> f32 {
        match self {
            Self::Eject => 0.0,
            Self::Insert => 0.25,
            Self::Blocked => 0.45,
        }
    }
}

/// What one pass of `BeltInventory.tick` works with.
struct Tick {
    /// The belt's speed, positive towards its end.
    direction_aware: f32,
    horizontal: bool,
    length: i32,
    /// What is beyond the belt's end, once a stack comes to ask.
    ending: Option<Ending>,
    /// Whether the clients are to hear of the belt.
    notify: bool,
}

/// `BeltInventory`: what the controller keeps of what is on its belt.
#[derive(Default)]
struct BeltInventory {
    items: Vec<TransportedItemStack>,
    to_insert: Vec<TransportedItemStack>,
    movement_positive: bool,
    /// `lazyClientItem`: the last stack handed on, kept a tick for the
    /// clients to see it leave.
    lazy_client_item: Option<TransportedItemStack>,
}

impl BeltInventory {
    /// `insert`: by its place along the belt, in the order of travel.
    fn insert(&mut self, item: TransportedItemStack) {
        let index = self
            .items
            .iter()
            .position(|stack| {
                let after = stack.belt_position > item.belt_position;
                after != self.movement_positive
            })
            .unwrap_or(self.items.len());
        self.items.insert(index, item);
    }

    /// `canInsertAtFromSide`.
    fn can_insert_at_from_side(
        &self,
        belt: &BeltBlockEntity,
        world: &World,
        segment: i32,
        side: BlockDirection,
    ) -> bool {
        let movement = belt.movement_facing(world);
        if movement == side.opposite() {
            return false;
        }
        let mut position = segment as f32;
        if movement != side {
            position += 0.5;
        } else if !self.movement_positive {
            position += 1.0;
        }
        !self
            .items
            .iter()
            .chain(&self.to_insert)
            .any(|stack| self.is_blocking(segment, side, position, stack))
    }

    /// `isBlocking`: a stack entered this segment from `side` and has not
    /// cleared the room of the next one.
    fn is_blocking(
        &self,
        segment: i32,
        side: BlockDirection,
        position: f32,
        stack: &TransportedItemStack,
    ) -> bool {
        stack.inserted_at == segment
            && stack.inserted_from == side
            && if self.movement_positive {
                stack.belt_position <= position + 1.0
            } else {
                stack.belt_position >= position - 1.0
            }
    }

    /// `BeltInventory.write` / `tick`: apply pending inserts and removals.
    fn flush(&mut self) -> bool {
        if self.to_insert.is_empty() && !self.items.iter().any(|item| item.removed) {
            return false;
        }
        for item in std::mem::take(&mut self.to_insert) {
            self.insert(item);
        }
        self.items.retain(|item| !item.removed);
        true
    }

    fn nbt(&mut self) -> NbtCompound {
        self.flush();
        let mut nbt = NbtCompound::new();
        let items: Vec<NbtTag> = self
            .items
            .iter()
            .map(|item| NbtTag::Compound(item.nbt()))
            .collect();
        nbt.put_list("Items", items);
        if let Some(lazy) = &self.lazy_client_item {
            nbt.put_compound("LazyItem", lazy.nbt());
        }
        nbt.put_bool("PositiveOrder", self.movement_positive);
        nbt
    }

    fn from_nbt(nbt: &NbtCompound) -> Self {
        let mut inventory = Self::default();
        if let Some(items) = nbt.get_list("Items") {
            for tag in items {
                if let Some(item) = tag
                    .extract_compound()
                    .and_then(TransportedItemStack::from_nbt)
                {
                    inventory.items.push(item);
                }
            }
        }
        inventory.lazy_client_item = nbt
            .get_compound("LazyItem")
            .and_then(TransportedItemStack::from_nbt);
        inventory.movement_positive = nbt.get_bool("PositiveOrder").unwrap_or(false);
        inventory
    }
}

/// Applies a [`super::TransportedResult`] produced during a belt tick.
fn apply_belt_result(
    inventory: &mut BeltInventory,
    current: &mut TransportedItemStack,
    before: &ItemStack,
    segment: i32,
    result: super::TransportedResult,
    notify: &mut bool,
) {
    if result.unchanged(before) {
        return;
    }
    *notify = true;
    match result {
        super::TransportedResult::DoNothing => {}
        super::TransportedResult::Remove => current.removed = true,
        super::TransportedResult::Convert { outputs, held } => {
            if let Some(mut held) = held {
                held.belt_position = segment as f32 + 0.5
                    - if inventory.movement_positive {
                        1.0 / 512.0
                    } else {
                        -1.0 / 512.0
                    };
                inventory.to_insert.push(held);
            }
            inventory.to_insert.extend(outputs);
            current.removed = true;
        }
    }
}

/// `BeltBlockEntity.CasingType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Casing {
    None,
    Andesite,
    Brass,
}

/// `BeltMovementHandler.TransportedEntityInfo`.
struct TransportedEntityInfo {
    ticks_since_last_collision: i32,
    last_collided_pos: BlockPos,
    last_collided_state: BlockStateId,
}

/// The chain a segment is in.
#[derive(Default)]
struct Chain {
    /// `controller`: the first segment; `None` until `initBelt`.
    controller: Option<BlockPos>,
    /// `beltLength`.
    length: i32,
    index: i32,
}

/// The dye names `NBTHelper.writeEnum` writes, `DyeColor`'s.
const DYED: [&str; 16] = [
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

/// Create's `BeltBlockEntity`.
pub struct BeltBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    chain: Mutex<Chain>,
    color: Mutex<Option<&'static str>>,
    casing: Mutex<Casing>,
    covered: AtomicBool,
    inventory: Mutex<BeltInventory>,
    passengers: Mutex<HashMap<i32, TransportedEntityInfo>>,
    tracker: VersionedInventoryTracker,
}

impl BeltBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            chain: Mutex::new(Chain::default()),
            color: Mutex::new(None),
            casing: Mutex::new(Casing::None),
            covered: AtomicBool::new(false),
            inventory: Mutex::new(BeltInventory::default()),
            passengers: Mutex::new(HashMap::new()),
            tracker: VersionedInventoryTracker::default(),
        }
    }

    pub(crate) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let belt = Self::new(position);
        *belt.lock_chain() = Chain {
            controller: if nbt.get_bool("IsController").unwrap_or(false) {
                Some(position)
            } else {
                read_block_pos(nbt, "Controller")
            },
            length: nbt.get_int("Length").unwrap_or(0),
            index: nbt.get_int("Index").unwrap_or(0),
        };
        *belt.lock_color() = nbt.get_string("Dye").and_then(|dye| {
            DYED.iter()
                .find(|name| name.eq_ignore_ascii_case(dye))
                .copied()
        });
        *belt.lock_casing() = match nbt.get_string("Casing").unwrap_or("NONE") {
            name if name.eq_ignore_ascii_case("andesite") => Casing::Andesite,
            name if name.eq_ignore_ascii_case("brass") => Casing::Brass,
            _ => Casing::None,
        };
        belt.covered
            .store(nbt.get_bool("Covered").unwrap_or(false), Ordering::Relaxed);
        if belt.is_controller() {
            *belt.lock_inventory() = BeltInventory::from_nbt(
                &nbt.get_compound("Inventory").cloned().unwrap_or_default(),
            );
        }
        *belt.lock_kinetic() = kinetics::read_nbt(nbt);
        belt
    }

    /// `BeltBlockEntity.clearKineticInformation`: forgets `Controller`/`Length`/`Index`
    /// when a belt is placed back by a contraption so `init_belt` rebuilds it.
    pub(super) fn clear_chain(&self) {
        *self.lock_chain() = Chain {
            controller: None,
            length: 0,
            index: 0,
        };
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_chain(&self) -> MutexGuard<'_, Chain> {
        self.chain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_color(&self) -> MutexGuard<'_, Option<&'static str>> {
        self.color
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_casing(&self) -> MutexGuard<'_, Casing> {
        self.casing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_inventory(&self) -> MutexGuard<'_, BeltInventory> {
        self.inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn state(&self, world: &World) -> BlockStateId {
        world.get_block_state_id(&self.position)
    }

    /// `isController`.
    fn is_controller(&self) -> bool {
        self.lock_chain().controller == Some(self.position)
    }

    /// `getController`: the first segment, or this one before `initBelt`.
    fn controller(&self) -> BlockPos {
        self.lock_chain().controller.unwrap_or(self.position)
    }

    /// `getSpeed`: 0 while over-stressed.
    pub(in crate::mods::create) fn speed(&self) -> f32 {
        let data = self.lock_kinetic();
        if data.over_stressed { 0.0 } else { data.speed }
    }

    /// `getBeltFacing`: the way the belt runs.
    fn belt_facing(&self, world: &World) -> Option<BlockDirection> {
        facing(self.state(world))
    }

    /// `getBeltMovementSpeed`.
    fn movement_speed(&self) -> f32 {
        self.speed() / 480.0
    }

    /// `getDirectionAwareBeltMovementSpeed`: positive towards the belt's end.
    fn direction_aware_speed(&self, world: &World) -> f32 {
        let Some(direction) = self.belt_facing(world) else {
            return 0.0;
        };
        let mut offset = axis_step(direction);
        if direction.to_axis() == Axis::X {
            offset *= -1;
        }
        self.movement_speed() * (offset as f32)
    }

    /// `getMovementFacing`.
    pub(in crate::mods::create) fn movement_facing(&self, world: &World) -> BlockDirection {
        let Some(direction) = self.belt_facing(world) else {
            return BlockDirection::North;
        };
        let axis = direction.to_axis();
        direction_on(axis, (self.movement_speed() < 0.0) == (axis == Axis::X))
    }

    /// `getMovementDirection`: the way things move on this segment, in
    /// blocks per tick; on a slope it includes the rise.
    fn movement_direction(
        &self,
        world: &World,
        first_half: bool,
        ignore_halves: bool,
    ) -> Vector3<i32> {
        let state = self.state(world);
        let Some(belt_facing) = facing(state) else {
            return Vector3::new(0, 0, 0);
        };
        let speed = self.speed();
        if speed == 0.0 {
            return Vector3::new(0, 0, 0);
        }
        let axis = belt_facing.to_axis();
        let slope = slope(state);
        let part = part(state);
        let mut movement_facing = direction_on(axis, axis != Axis::X);
        if speed < 0.0 {
            movement_facing = movement_facing.opposite();
        }
        let movement = movement_facing.to_offset();
        let slope_before_half = (part == Part::End) == (axis_step(belt_facing) > 0);
        let not_horizontal = slope != Slope::Horizontal;
        let on_slope = not_horizontal
            && (part == Part::Middle || slope_before_half == first_half || ignore_halves);
        let moving_up = on_slope
            && slope
                == (if movement_facing == belt_facing {
                    Slope::Upward
                } else {
                    Slope::Downward
                });
        if !on_slope {
            return movement;
        }
        Vector3::new(movement.x, i32::from(moving_up) * 2 - 1, movement.z)
    }

    /// `getBeltChainDirection`.
    fn belt_chain_direction(&self, world: &World) -> Vector3<i32> {
        self.movement_direction(world, true, true)
    }

    /// `BeltBlockEntity.tick`: the chain is found, the network is seen to,
    /// and a controller moves what is on its belt.
    fn tick_belt(&self, world: &Arc<World>) {
        // The chain is found when it is not known yet, or when the segment
        // moved with a sub-level and its controller is no longer where it
        // remembered it.
        let chain = self.lock_chain();
        let unlinked = chain.length == 0
            || chain.controller.is_some_and(|controller| {
                controller != self.position && world.get_block(&controller).name != "create:belt"
            });
        drop(chain);
        if unlinked {
            init_belt(world, &self.position);
        }
        if count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        if world.get_block(&self.position).name != "create:belt" || !self.is_controller() {
            return;
        }
        self.tick_inventory(world);
        let moving = self.speed() != 0.0;
        self.collide_entities(world, moving);
        if moving {
            self.carry_passengers(world);
        }
    }

    /// `BeltInventory.tick`, from the controller.
    fn tick_inventory(&self, world: &Arc<World>) {
        let length = self.lock_chain().length;
        let mut inventory = self.lock_inventory();
        let mut notify = false;
        if let Some(lazy) = inventory.lazy_client_item.as_mut() {
            if lazy.locked {
                inventory.lazy_client_item = None;
            } else {
                lazy.locked = true;
            }
        }
        if inventory.flush() {
            notify = true;
        }
        let speed = self.speed();
        if speed != 0.0 {
            let direction_aware = self.direction_aware_speed(world);
            if inventory.movement_positive != (direction_aware > 0.0) {
                inventory.movement_positive = direction_aware > 0.0;
                inventory.items.reverse();
                notify = true;
            }
            let mut tick = Tick {
                direction_aware,
                horizontal: slope(self.state(world)) == Slope::Horizontal,
                length,
                ending: None,
                notify: false,
            };
            let items = std::mem::take(&mut inventory.items);
            let mut kept = Vec::with_capacity(items.len());
            let mut before: Option<TransportedItemStack> = None;
            for mut current in items {
                if current.removed || current.stack.is_empty() {
                    notify = true;
                    continue;
                }
                let in_front = before.take();
                current.prev_belt_position = current.belt_position;
                current.prev_side_offset = current.side_offset;
                if !current.stack.is_empty() && !current.locked_externally {
                    if self.move_along(
                        world,
                        &mut inventory,
                        &mut current,
                        in_front.as_ref(),
                        &mut tick,
                    ) {
                        before = Some(current);
                        continue;
                    }
                } else if current.locked_externally {
                    current.locked_externally = false;
                }
                before = Some(current.clone());
                kept.push(current);
            }
            inventory.items = kept;
            notify |= tick.notify;
        }
        drop(inventory);
        if notify {
            self.send_data(world);
        }
    }

    /// One stack's turn in `BeltInventory.tick`: it moves up to the stack
    /// in front and the belt's end; whether it left the belt.
    fn move_along(
        &self,
        world: &Arc<World>,
        inventory: &mut BeltInventory,
        current: &mut TransportedItemStack,
        in_front: Option<&TransportedItemStack>,
        tick: &mut Tick,
    ) -> bool {
        let positive = inventory.movement_positive;
        let mut movement = tick.direction_aware;
        let mut no_movement = false;
        if let Some(in_front) = in_front {
            let diff = in_front.belt_position - current.belt_position;
            no_movement = diff.abs() <= SPACING;
            movement = if positive {
                movement.min(diff - SPACING)
            } else {
                movement.max(diff + SPACING)
            };
        }
        let mut diff_to_end = if positive {
            tick.length as f32 - current.belt_position
        } else {
            -current.belt_position
        };
        if diff_to_end.abs() < movement.abs() + 1.0 {
            let end = *tick
                .ending
                .get_or_insert_with(|| self.resolve_ending(world, inventory));
            diff_to_end += if positive {
                -end.margin()
            } else {
                end.margin()
            };
        }
        let limited = if positive {
            movement.min(diff_to_end)
        } else {
            movement.max(diff_to_end)
        };
        if tick.horizontal {
            let before = current.stack.clone();
            if self.handle_belt_processing(
                world,
                inventory,
                current,
                current.belt_position + limited,
                no_movement,
                &mut tick.notify,
            ) {
                tick.notify = true;
                return true;
            }
            if !ItemStack::are_equal(&before, &current.stack) {
                tick.notify = true;
            }
            if current.locked {
                return false;
            }
        }
        if self.check_for_funnels(
            world,
            current,
            current.belt_position + limited,
            positive,
            &mut tick.notify,
        ) {
            return false;
        }
        if no_movement {
            return false;
        }
        if self.check_for_crushers(
            world,
            current,
            current.belt_position + limited,
            positive,
            &mut tick.notify,
        ) {
            return false;
        }
        current.belt_position += limited;
        let to_middle = current.target_side_offset() - current.side_offset;
        current.side_offset +=
            (to_middle * limited.abs() * 6.0).clamp(-to_middle.abs(), to_middle.abs());
        limited != movement
            && tick.ending.is_some()
            && self.leave_belt(
                world,
                inventory,
                tick.ending.unwrap_or(Ending::Eject),
                current,
                &mut tick.notify,
            )
    }

    /// What happens when a stack reaches the belt's end: it leaves, or is
    /// held; whether it is gone.
    fn leave_belt(
        &self,
        world: &Arc<World>,
        inventory: &mut BeltInventory,
        ending: Ending,
        current: &mut TransportedItemStack,
        notify: &mut bool,
    ) -> bool {
        match ending {
            Ending::Eject => {
                self.eject(world, current);
                *notify = true;
                true
            }
            Ending::Insert => {
                let next = self.beyond_the_end(world, inventory.movement_positive);
                let Some(input) = direct_input_at(world, &next) else {
                    return false;
                };
                let movement_facing = self.movement_facing(world);
                if !can_insert_from_side(&input, world, movement_facing) {
                    return false;
                }
                let before = current.stack.clone();
                let remainder = handle_insertion(&input, world, current, movement_facing, false);
                if ItemStack::are_equal(&remainder, &before) {
                    return false;
                }
                *notify = true;
                if remainder.is_empty() {
                    current.locked = false;
                    inventory.lazy_client_item = Some(current.clone());
                    return true;
                }
                current.stack = remainder;
                false
            }
            Ending::Blocked => false,
        }
    }

    /// `BeltHelper.getPositionForOffset` of the block just beyond the belt's end.
    fn beyond_the_end(&self, world: &Arc<World>, positive: bool) -> BlockPos {
        let chain = self.lock_chain();
        position_for_offset(
            chain.controller.unwrap_or(self.position),
            self.belt_facing(world).unwrap_or(BlockDirection::North),
            slope(self.state(world)),
            chain.length,
            if positive { chain.length } else { -1 },
        )
    }

    /// `resolveEnding`: what is beyond the belt's end.
    fn resolve_ending(&self, world: &Arc<World>, inventory: &BeltInventory) -> Ending {
        let next = self.beyond_the_end(world, inventory.movement_positive);
        if direct_input_at(world, &next).is_some() {
            return Ending::Insert;
        }
        let (_, state) = world.get_block_and_state(&next);
        if state.is_side_solid(self.movement_facing(world).opposite()) {
            Ending::Blocked
        } else {
            Ending::Eject
        }
    }

    /// `eject`: a stack leaves the belt as an item, the way the belt moves.
    fn eject(&self, world: &Arc<World>, item: &TransportedItemStack) {
        let chain = self.lock_chain();
        let direction = self.belt_facing(world).unwrap_or(BlockDirection::North);
        let slope = slope(self.state(world));
        let length = chain.length;
        let controller = chain.controller.unwrap_or(self.position);
        drop(chain);
        let mut out_pos =
            vector_for_offset(controller, direction, slope, length, item.belt_position);
        let speed = self.movement_speed().abs().max(0.125);
        let chain_direction = self.belt_chain_direction(world);
        let out_motion = Vector3::new(
            f64::from(chain_direction.x),
            f64::from(chain_direction.y),
            f64::from(chain_direction.z),
        ) * f64::from(speed)
            + Vector3::new(0.0, 0.125, 0.0);
        if out_motion.length() > 0.0 {
            out_pos += out_motion.normalize() * 0.001;
        }
        world.drop_stack_at(
            out_pos + Vector3::new(0.0, 0.375, 0.0),
            out_motion,
            item.stack.clone(),
        );
    }

    /// `BeltBlock.entityInside` over the whole belt, the way an entity's
    /// own tick has it: everything in the belt's blocks, each block its box
    /// covers in a level's order. An item is taken by the belt under it,
    /// anything else remembered as a passenger there while the belt moves.
    fn collide_entities(&self, world: &Arc<World>, moving: bool) {
        let chain = self.lock_chain();
        let (controller, length) = (chain.controller.unwrap_or(self.position), chain.length);
        drop(chain);
        let Some(direction) = self.belt_facing(world) else {
            return;
        };
        let slope = slope(self.state(world));
        // The blocks the belt covers, from the controller's corner.
        let mut low = controller.0.to_f64();
        let mut high = low.add_raw(1.0, 1.0, 1.0);
        for segment in 1..length {
            let at = position_for_offset(controller, direction, slope, length, segment)
                .0
                .to_f64();
            low = Vector3::new(low.x.min(at.x), low.y.min(at.y), low.z.min(at.z));
            high = Vector3::new(
                high.x.max(at.x + 1.0),
                high.y.max(at.y + 1.0),
                high.z.max(at.z + 1.0),
            );
        }
        for entity in world.get_entities_at_box(&BoundingBox::new(low, high)) {
            let box_ = entity.get_entity().bounding_box.load();
            // `Entity.checkInsideBlocks` keeps a hair off the box's edges.
            let from = BlockPos::floored_v(box_.min.add_raw(0.001, 0.001, 0.001));
            let to = BlockPos::floored_v(box_.max.add_raw(-0.001, -0.001, -0.001));
            for at in BlockPos::iterate(from, to) {
                let Some(segment) = belt_at(world, &at) else {
                    continue;
                };
                let Some(belt) = as_belt(&segment) else {
                    continue;
                };
                let state = world.get_block_state_id(&at);
                if !can_transport(state) {
                    continue;
                }
                let controller_at = belt.controller();
                let Some(carrier) = belt_at(world, &controller_at) else {
                    continue;
                };
                let Some(carrier) = as_belt(&carrier) else {
                    continue;
                };
                if let Some(item) = entity.get_item_entity() {
                    if !item.get_entity().is_removed() && item.get_entity().velocity.load().y <= 0.0
                    {
                        let index = belt.lock_chain().index;
                        carrier.insert_item_entity(world, item, index);
                    }
                    continue;
                }
                if !moving || !can_be_transported(&entity) {
                    continue;
                }
                let mut passengers = carrier.lock_passengers();
                if let Some(info) = passengers.get_mut(&entity.get_entity().entity_id) {
                    if info.ticks_since_last_collision != 0
                        || at == BlockPos::floored_v(entity.get_entity().pos.load())
                    {
                        info.refresh(at, state);
                    }
                } else {
                    passengers.insert(
                        entity.get_entity().entity_id,
                        TransportedEntityInfo::new(at, state),
                    );
                    entity.get_entity().on_ground.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// `ItemHandlerBeltSegment.insertItem` for an item entity on the belt:
    /// whether it was taken.
    fn insert_item_entity(&self, world: &Arc<World>, item: &ItemEntity, segment: i32) -> bool {
        let mut stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut inventory = self.lock_inventory();
        if !inventory.can_insert_at_from_side(self, world, segment, BlockDirection::Up) {
            return false;
        }
        let max = stack.get_max_stack_size();
        let remainder = stack.item_count.saturating_sub(max);
        stack.item_count -= remainder;
        let mut transported = TransportedItemStack::new(stack.clone());
        transported.inserted_at = segment;
        let towards = if inventory.movement_positive {
            -1.0
        } else {
            1.0
        };
        transported.belt_position = (segment as f32) + 0.5 + towards / 16.0;
        transported.prev_belt_position = transported.belt_position;
        inventory.to_insert.push(transported);
        drop(inventory);
        let mut held = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.item_count <= stack.item_count {
            drop(held);
            item.get_entity().remove();
        } else {
            held.item_count -= stack.item_count;
        }
        self.send_data(world);
        true
    }

    fn lock_passengers(&self) -> MutexGuard<'_, HashMap<i32, TransportedEntityInfo>> {
        self.passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The controller's passengers are carried, or forgotten when they left.
    fn carry_passengers(&self, world: &Arc<World>) {
        let sloped = slope(self.state(world)) != Slope::Horizontal;
        let (moving, gone) = {
            let mut passengers = self.lock_passengers();
            let mut moving = Vec::new();
            let mut gone = Vec::new();
            for (id, info) in passengers.iter_mut() {
                let Some(entity) = world.get_entity_by_id(*id) else {
                    gone.push(*id);
                    continue;
                };
                let left =
                    info.ticks_since_last_collision > if sloped { OFF_SLOPED } else { OFF_FLAT };
                if left || !can_be_transported(&entity) {
                    gone.push(*id);
                    continue;
                }
                info.ticks_since_last_collision += 1;
                moving.push((entity, info.last_collided_pos, info.last_collided_state));
            }
            (moving, gone)
        };
        for (entity, at, state) in moving {
            self.transport_entity(world, &entity, at, state);
        }
        if !gone.is_empty() {
            let mut passengers = self.lock_passengers();
            for id in gone {
                passengers.remove(&id);
            }
        }
    }

    /// `BeltMovementHandler.transportEntity`: a passenger is moved the way
    /// the belt moves under it.
    fn transport_entity(
        &self,
        world: &Arc<World>,
        entity: &Arc<dyn EntityBase>,
        at: BlockPos,
        _state: BlockStateId,
    ) {
        let entity_base = entity.get_entity();
        if entity.get_player().is_some() {
            // The client moves its own player along a belt; the server
            // would only fight it.
            return;
        }
        let Some((movement, moving_down, on_slope)) = self.passenger_motion(world, entity, at)
        else {
            return;
        };
        let movement_speed = self.movement_speed();
        if movement_speed.abs() < 0.5 {
            let check = movement.normalize() * 0.5;
            let bb = entity_base.bounding_box.load();
            let check_bb = BoundingBox::new(bb.min, bb.max)
                .shift(check)
                .contract_all(check.x.abs())
                .contract_all(check.y.abs())
                .contract_all(check.z.abs());
            // `shouldIgnoreBlocking`: items are ignored, and the entity itself.
            let blocked = world.get_entities_at_box(&check_bb).iter().any(|other| {
                other.get_item_entity().is_none()
                    && other.get_entity().entity_id != entity_base.entity_id
                    && !rides(entity_base, other)
            });
            if blocked {
                entity_base.velocity.store(Vector3::new(0.0, 0.0, 0.0));
                if let Some(info) = self.lock_passengers().get_mut(&entity_base.entity_id) {
                    info.ticks_since_last_collision -= 1;
                }
                return;
            }
        }
        if let Some(living) = entity.get_living_entity() {
            living.fall_distance.store(0.0);
        }
        if movement.y > 0.0 {
            entity_base.move_entity(
                entity.as_ref(),
                Vector3::new(0.0, -movement.y.abs().max(0.13), 0.0),
            );
            entity_base.move_entity(entity.as_ref(), Vector3::new(movement.x, 0.0, movement.z));
        } else if moving_down {
            entity_base.move_entity(entity.as_ref(), Vector3::new(movement.x, 0.0, movement.z));
            entity_base.move_entity(entity.as_ref(), Vector3::new(0.0, movement.y, 0.0));
        } else {
            entity_base.move_entity(entity.as_ref(), movement);
        }
        entity_base.on_ground.store(true, Ordering::Relaxed);
        let now = BlockPos::floored_v(entity_base.pos.load());
        let moved_past = on_slope
            && (world.get_block(&now).name == "create:belt"
                || world.get_block(&now.down()).name == "create:belt");
        if moved_past && !moving_down && movement_speed.abs() > 0.0 {
            let pos = entity_base.pos.load();
            entity_base.set_pos(Vector3::new(pos.x, pos.y + movement.y, pos.z));
        }
        if moved_past {
            entity_base.velocity.store(movement);
        }
    }

    /// The first half of `transportEntity`: how the passenger at `at` is
    /// to move this tick, and whether that is up or down a slope; `None`
    /// when it is not on this belt after all.
    fn passenger_motion(
        &self,
        world: &Arc<World>,
        entity: &Arc<dyn EntityBase>,
        at: BlockPos,
    ) -> Option<(Vector3<f64>, bool, bool)> {
        let entity_base = entity.get_entity();
        let position = entity_base.pos.load();
        let below_passenger = BlockPos::floored_v(position);
        let (_, belt_state) = world.get_block_and_state(&at);
        let collided = belt_at(world, &at).is_some();
        let between_belts =
            belt_at(world, &below_passenger).is_some_and(|below| below.get_position() != at);
        if !collided || between_belts {
            return None;
        }
        let slope = slope(belt_state.id);
        let not_horizontal = slope != Slope::Horizontal;
        if self.speed().abs() < 1.0 || position.y - 0.25 < f64::from(at.0.y) {
            return None;
        }
        slow_down(entity);
        let belt_facing = facing(belt_state.id).unwrap_or(BlockDirection::North);
        let axis = belt_facing.to_axis();
        let movement_speed = self.movement_speed();
        let offset = direction_on(axis, axis != Axis::X).to_offset();
        let mut movement = Vector3::new(
            f64::from(offset.x) * f64::from(movement_speed),
            f64::from(offset.y) * f64::from(movement_speed),
            f64::from(offset.z) * f64::from(movement_speed),
        );
        let diff_center = if axis == Axis::Z {
            f64::from(at.0.x) + 0.5 - position.x
        } else {
            f64::from(at.0.z) + 0.5 - position.z
        };
        if diff_center.abs() > 0.75 {
            return None;
        }
        let relative_y = position.y - f64::from(at.0.y);
        let on_slope = not_horizontal && on_slope(part(belt_state.id), slope, relative_y);
        let movement_facing = self.movement_facing(world);
        let mut moving_down = on_slope
            && slope
                == (if movement_facing == belt_facing {
                    Slope::Downward
                } else {
                    Slope::Upward
                });
        let mut moving_up = on_slope
            && slope
                == (if movement_facing == belt_facing {
                    Slope::Upward
                } else {
                    Slope::Downward
                });
        if axis == Axis::Z {
            std::mem::swap(&mut moving_down, &mut moving_up);
        }
        let along = f64::from(movement_speed.abs());
        if moving_up {
            movement.y += along;
        }
        if moving_down {
            movement.y -= along;
        }
        // An entity walking on its own is not centred; Pumpkin has no input
        // to read, so its own velocity stands in.
        let walking = {
            let velocity = entity_base.velocity.load();
            velocity.x != 0.0 || velocity.z != 0.0
        };
        if !walking {
            let across = belt_facing.rotate_clockwise();
            movement += Vector3::new(
                f64::from(across.to_offset().x),
                0.0,
                f64::from(across.to_offset().z),
            ) * (diff_center * f64::from(movement_speed.abs().min(0.1)) * 4.0);
        }
        Some((movement, moving_down, on_slope))
    }

    /// `BeltInventory.handleBeltProcessingAndCheckIfRemoved`: lets a processor
    /// two blocks above a horizontal belt hold and convert passing stacks.
    fn handle_belt_processing(
        &self,
        world: &Arc<World>,
        inventory: &mut BeltInventory,
        current: &mut TransportedItemStack,
        next_offset: f32,
        no_movement: bool,
        notify: &mut bool,
    ) -> bool {
        let positive = inventory.movement_positive;
        let chain = self.lock_chain();
        let (controller, length) = (chain.controller.unwrap_or(self.position), chain.length);
        drop(chain);
        let direction = self.belt_facing(world).unwrap_or(BlockDirection::North);
        let slope = slope(self.state(world));

        if current.locked {
            let current_segment = current.belt_position as i32;
            let space = position_for_offset(controller, direction, slope, length, current_segment);
            let Some(entity) = super::processor_above(world, &space) else {
                current.locked = false;
                *notify = true;
                return false;
            };
            let Some(processor) = entity.belt_processor() else {
                current.locked = false;
                *notify = true;
                return false;
            };
            let before = current.stack.clone();
            let (outcome, result) = processor.held(world, current, &space);
            apply_belt_result(inventory, current, &before, current_segment, result, notify);
            return match outcome {
                super::Processing::Remove => true,
                super::Processing::Hold => false,
                super::Processing::Pass => {
                    current.locked = false;
                    *notify = true;
                    false
                }
            };
        }

        if no_movement {
            return false;
        }

        if current.belt_position > 0.5 || positive {
            let first_upcoming = (current.belt_position + if positive { 0.5 } else { -0.5 }) as i32;
            let step = if positive { 1 } else { -1 };
            let mut segment = first_upcoming;
            while if positive {
                segment as f32 + 0.5 <= next_offset
            } else {
                segment as f32 + 0.5 >= next_offset
            } {
                if segment < 0 || segment >= length {
                    segment += step;
                    continue;
                }
                let space = position_for_offset(controller, direction, slope, length, segment);
                if let Some(entity) = super::processor_above(world, &space)
                    && !super::is_processing_blocked(world, &space)
                    && let Some(processor) = entity.belt_processor()
                {
                    let before = current.stack.clone();
                    let (outcome, result) = processor.received(world, current, &space);
                    apply_belt_result(inventory, current, &before, segment, result, notify);
                    match outcome {
                        super::Processing::Remove => return true,
                        super::Processing::Hold => {
                            current.belt_position = segment as f32
                                + 0.5
                                + if positive { 1.0 / 512.0 } else { -1.0 / 512.0 };
                            current.locked = true;
                            *notify = true;
                            return false;
                        }
                        super::Processing::Pass => {}
                    }
                }
                segment += step;
            }
        }
        false
    }

    /// `BeltInventory.applyToEachWithin` on the belt owning `self`: lets a
    /// processor such as an encased fan work on stacks within `max_distance`
    /// of this segment's centre.
    pub(in crate::mods::create) fn process_segment<F>(
        &self,
        world: &Arc<World>,
        max_distance: f32,
        mut process: F,
    ) where
        F: FnMut(&mut TransportedItemStack) -> super::TransportedResult,
    {
        let chain = self.lock_chain();
        let (controller_pos, index) = (chain.controller.unwrap_or(self.position), chain.index);
        drop(chain);
        let Some(controller_entity) = belt_at(world, &controller_pos) else {
            return;
        };
        let Some(controller) = as_belt(&controller_entity) else {
            return;
        };
        let center = index as f32 + 0.5;
        let mut dirty = false;
        let mut inventory = controller.lock_inventory();
        let positive = inventory.movement_positive;
        let mut added = Vec::new();
        for item in &mut inventory.items {
            if item.removed || (center - item.belt_position).abs() >= max_distance {
                continue;
            }
            let before = item.stack.clone();
            let result = process(item);
            if result.unchanged(&before) {
                continue;
            }
            dirty = true;
            match result {
                super::TransportedResult::DoNothing => {}
                super::TransportedResult::Remove => item.removed = true,
                super::TransportedResult::Convert { outputs, held } => {
                    if let Some(mut held) = held {
                        held.belt_position =
                            index as f32 + 0.5 - if positive { 1.0 / 512.0 } else { -1.0 / 512.0 };
                        added.push(held);
                    }
                    added.extend(outputs);
                    item.removed = true;
                }
            }
        }
        inventory.to_insert.extend(added);
        drop(inventory);
        if dirty {
            controller.send_data(world);
        }
    }

    /// `BeltFunnelInteractionHandler.checkForFunnels`: an item crossing a
    /// taking belt funnel goes into the funnel's inventory, or waits at a
    /// blocking funnel's face.
    fn check_for_funnels(
        &self,
        world: &Arc<World>,
        current: &mut TransportedItemStack,
        next_offset: f32,
        positive: bool,
        notify: &mut bool,
    ) -> bool {
        let chain = self.lock_chain();
        let (controller, length) = (chain.controller.unwrap_or(self.position), chain.length);
        drop(chain);
        let direction = self.belt_facing(world).unwrap_or(BlockDirection::North);
        let slope = slope(self.state(world));
        let movement_facing = self.movement_facing(world);
        let step = if positive { 1 } else { -1 };
        let mut segment = (current.belt_position.floor() as i32).clamp(0, length - 1);
        while if positive {
            f64::from(segment) <= f64::from(next_offset)
        } else {
            f64::from(segment + 1) >= f64::from(next_offset)
        } {
            let seg_pos = position_for_offset(controller, direction, slope, length, segment);
            let funnel_pos = seg_pos.up();
            let funnel_state = world.get_block_state_id(&funnel_pos);
            if !funnel::is_belt_funnel(funnel_state) {
                if matches!(
                    Block::from_state_id(funnel_state).name,
                    crate::mods::create::logistics::tunnel::ANDESITE_TUNNEL
                        | crate::mods::create::logistics::tunnel::BRASS_TUNNEL
                ) {
                    let entry = segment as f32 + 0.5;
                    let crossed =
                        (next_offset > entry && positive) || (next_offset < entry && !positive);
                    let prev_crossed = (current.belt_position > entry && positive)
                        || (current.belt_position < entry && !positive);
                    if crossed && !prev_crossed {
                        let before_count = current.stack.item_count;
                        if crate::mods::create::logistics::tunnel::handle_belt_tunnel(
                            world,
                            seg_pos,
                            movement_facing,
                            current,
                        ) {
                            if current.stack.is_empty() {
                                current.removed = true;
                                *notify = true;
                            } else {
                                current.belt_position = entry;
                            }
                            return true;
                        }
                        if current.stack.item_count != before_count {
                            *notify = true;
                        }
                    }
                }
                segment += step;
                continue;
            }
            let Some(funnel_facing) = funnel::funnel_facing(funnel_state) else {
                segment += step;
                continue;
            };
            let blocking = funnel_facing == movement_facing.opposite();
            if funnel_facing == movement_facing
                || funnel::belt_funnel_shape(funnel_state) == Some("pushing")
            {
                segment += step;
                continue;
            }

            let mut funnel_entry = segment as f32 + 0.5;
            if funnel::belt_funnel_shape(funnel_state) == Some("extended") {
                funnel_entry += 0.499 * if positive { -1.0 } else { 1.0 };
            }
            let has_crossed = (next_offset > funnel_entry && positive)
                || (next_offset < funnel_entry && !positive);
            if !has_crossed {
                return false;
            }
            if blocking {
                current.belt_position = funnel_entry;
            }
            if mods::state_prop(funnel_state, "powered") == Some("true") {
                if blocking {
                    return true;
                }
                segment += step;
                continue;
            }
            let Some(funnel_be) = funnel::funnel_at(world, &funnel_pos) else {
                return true;
            };
            if self.try_insert_into_belt_funnel(
                world,
                &funnel_be,
                funnel_state,
                current,
                blocking,
                notify,
            ) {
                return true;
            }
            segment += step;
        }
        false
    }

    /// Inserts `current` into the taking belt funnel `funnel_be`; returns true
    /// when a blocking funnel should stop further movement this tick.
    fn try_insert_into_belt_funnel(
        &self,
        world: &Arc<World>,
        funnel_be: &funnel::FunnelBlockEntity,
        funnel_state: BlockStateId,
        current: &mut TransportedItemStack,
        blocking: bool,
        notify: &mut bool,
    ) -> bool {
        let Some(inv_pos) = funnel_be.target_inventory_pos(funnel_state) else {
            return blocking;
        };
        let Some(handler) = inventory::handler_at(world, &inv_pos) else {
            return blocking;
        };
        if !funnel_be.accepts(funnel_state, &current.stack)
            || self.tracker.still_waiting(handler.as_ref(), inv_pos)
        {
            return blocking;
        }

        let amount = funnel_be.amount_to_extract(world, funnel_state);
        let mode = funnel_be.mode_to_extract(world, funnel_state);
        let mut to_insert = current.stack.clone();
        if mode != ExtractionCountMode::UpTo {
            if amount > to_insert.item_count {
                return blocking;
            }
            to_insert = to_insert.copy_with_count(amount.min(to_insert.item_count));
            if !inventory::insert_stacked(handler.as_ref(), &to_insert, true).is_empty() {
                return blocking;
            }
            self.tracker.await_new_version(handler.as_ref(), inv_pos);
        }

        let remainder = inventory::insert_stacked(handler.as_ref(), &to_insert, false);
        if remainder.are_equal(&to_insert) {
            self.tracker.await_new_version(handler.as_ref(), inv_pos);
            return blocking;
        }

        let not_filled = current.stack.item_count - to_insert.item_count;
        current.stack = if !remainder.is_empty() {
            remainder.copy_with_count(remainder.item_count + not_filled)
        } else if not_filled > 0 {
            current.stack.copy_with_count(not_filled)
        } else {
            ItemStack::EMPTY.clone()
        };
        funnel_be.flap(world, true);
        *notify = true;
        blocking
    }

    /// `BeltBlockEntity.isOccupied`: whether inserting onto this segment from
    /// `side` is currently blocked.
    fn is_segment_occupied(&self, world: &Arc<World>, side: BlockDirection) -> bool {
        let controller = belt_at(world, &self.controller());
        let Some(controller) = controller.as_ref().and_then(|entity| as_belt(entity)) else {
            return true;
        };
        if self.speed() == 0.0 || self.movement_facing(world) == side.opposite() {
            return true;
        }
        let segment = self.lock_chain().index;
        let inventory = controller.lock_inventory();
        !inventory.can_insert_at_from_side(self, world, segment, side)
    }

    /// `BeltCrusherInteractionHandler.checkForCrushers`: an item passing
    /// under a controller that faces the way the belt moves is put into
    /// it, or held at its entry; whether it is not to move on.
    fn check_for_crushers(
        &self,
        world: &Arc<World>,
        current: &mut TransportedItemStack,
        next_offset: f32,
        positive: bool,
        notify: &mut bool,
    ) -> bool {
        let chain = self.lock_chain();
        let (controller, length) = (chain.controller.unwrap_or(self.position), chain.length);
        drop(chain);
        let direction = self.belt_facing(world).unwrap_or(BlockDirection::North);
        let slope = slope(self.state(world));
        let step = if positive { 1 } else { -1 };
        let mut segment = (current.belt_position.floor() as i32).clamp(0, length - 1);
        while if positive {
            f64::from(segment) <= f64::from(next_offset)
        } else {
            f64::from(segment + 1) >= f64::from(next_offset)
        } {
            let at = position_for_offset(controller, direction, slope, length, segment).up();
            let (_, state) = world.get_block_and_state(&at);
            if world.get_block(&at).name == "create:crushing_wheel_controller"
                && facing(state.id) == Some(self.movement_facing(world))
            {
                let mut crusher_entry = segment as f32 + 0.5;
                crusher_entry += 0.399 * if positive { -1.0 } else { 1.0 };
                let post_crusher_entry = crusher_entry + 0.799 * if positive { 1.0 } else { -1.0 };
                let crossed = if positive {
                    next_offset > crusher_entry && next_offset < post_crusher_entry
                } else {
                    next_offset < crusher_entry && next_offset > post_crusher_entry
                };
                if !crossed {
                    return false;
                }
                current.belt_position = crusher_entry;
                if let Some(entity) = crusher::controller_at(world, &at)
                    && let Some(crusher) = crusher::as_controller(&entity)
                {
                    let to_insert = current.stack.clone();
                    let remainder = crusher.insert_stack(world, &to_insert, false);
                    if ItemStack::are_equal(&to_insert, &remainder) {
                        return true;
                    }
                    let not_filled = current.stack.item_count - to_insert.item_count;
                    current.stack = if !remainder.is_empty() {
                        remainder.copy_with_count(remainder.item_count + not_filled)
                    } else if not_filled > 0 {
                        current.stack.copy_with_count(not_filled)
                    } else {
                        ItemStack::EMPTY.clone()
                    };
                    *notify = true;
                }
                return true;
            }
            segment += step;
        }
        false
    }

    /// `BeltBlockEntity.tryInsertingFromSide`: what arrives at this segment
    /// from `side` goes onto the belt; what did not fit is left.
    fn try_inserting_from_side(
        &self,
        world: &Arc<World>,
        transported: &mut TransportedItemStack,
        side: BlockDirection,
        simulate: bool,
    ) -> ItemStack {
        let segment = self.lock_chain().index;
        // The controller's inventory takes it, whichever segment it arrives at.
        let controller = belt_at(world, &self.controller());
        let Some(controller) = controller.as_ref().and_then(|entity| as_belt(entity)) else {
            return transported.stack.clone();
        };
        let mut inventory = controller.lock_inventory();
        if !can_transport(self.state(world))
            || self.speed() == 0.0
            || !inventory.can_insert_at_from_side(self, world, segment, side)
        {
            return transported.stack.clone();
        }
        if simulate {
            return ItemStack::EMPTY.clone();
        }
        let direction_aware = self.direction_aware_speed(world);
        transported.belt_position = (segment as f32) + 0.5 - direction_aware.signum() / 16.0;
        let movement_facing = self.movement_facing(world);
        if side.to_axis() != Axis::Y {
            self.place_from_the_side(world, transported, side, movement_facing);
        }
        transported.prev_side_offset = transported.side_offset;
        transported.inserted_at = segment;
        transported.inserted_from = side;
        transported.prev_belt_position = transported.belt_position;
        inventory.to_insert.push(transported.clone());
        drop(inventory);
        controller.send_data(world);
        ItemStack::EMPTY.clone()
    }

    /// The place a stack gets that enters this segment from `side` on the
    /// side: beside the belt's line, or at its end when it comes head on.
    fn place_from_the_side(
        &self,
        world: &Arc<World>,
        transported: &mut TransportedItemStack,
        side: BlockDirection,
        movement_facing: BlockDirection,
    ) {
        if movement_facing != side {
            let mut offset = (axis_step(side) as f32) * 0.675;
            if side.to_axis() == Axis::X {
                offset *= -1.0;
            }
            transported.side_offset = offset;
            return;
        }
        let segment = self.lock_chain().index;
        let direction_aware = self.direction_aware_speed(world);
        let extra = if transported.prev_belt_position != 0.0
            && belt_at(
                world,
                &self.position.offset(movement_facing.opposite().to_offset()),
            )
            .is_some()
        {
            0.26
        } else {
            0.0
        };
        transported.belt_position = if direction_aware > 0.0 {
            (segment as f32) - extra
        } else {
            (segment as f32) + 1.0 + extra
        };
    }

    /// `applyToEachWithin`: what lies within `max_distance` of `position`
    /// along the belt goes through `process`; what it takes is gone at the
    /// next tick. Whether anything was.
    fn apply_to_each_within(
        &self,
        position: f32,
        max_distance: f32,
        process: &mut dyn FnMut(&mut TransportedItemStack) -> bool,
    ) -> bool {
        let mut inventory = self.lock_inventory();
        let mut changed = false;
        for item in &mut inventory.items {
            if item.removed || (position - item.belt_position).abs() >= max_distance {
                continue;
            }
            if process(item) {
                item.removed = true;
                changed = true;
            }
        }
        changed
    }

    /// `sendData`: the clients hear of the segment.
    fn send_data(&self, world: &Arc<World>) {
        if let Some(entity) = belt_at(world, &self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `BeltBlockEntity.applyColor`: the whole belt takes the dye.
    fn apply_color(&self, world: &Arc<World>, dye: Option<&'static str>) -> bool {
        if *self.lock_color() == dye {
            return false;
        }
        for at in belt_chain(world, &self.controller()) {
            if let Some(segment) = belt_at(world, &at)
                && let Some(belt) = as_belt(&segment)
            {
                *belt.lock_color() = dye;
                world.update_block_entity(&segment);
            }
        }
        true
    }

    /// `BeltBlockEntity.setCasingType`.
    /// Whether any transported stack on this belt sits within 0.45 blocks of
    /// `segment_pos`'s center and satisfies `pred` (for `SmartObserverBlockEntity`).
    #[must_use]
    pub(in crate::mods::create) fn has_matching_item_near_segment(
        &self,
        world: &World,
        segment_pos: &BlockPos,
        mut pred: impl FnMut(&ItemStack) -> bool,
    ) -> bool {
        let controller_pos = self.controller();
        let Some(ctrl_be) = belt_at(world, &controller_pos) else {
            return false;
        };
        let Some(ctrl) = as_belt(&ctrl_be) else {
            return false;
        };
        let seg_index = if *segment_pos == self.position {
            self.lock_chain().index
        } else {
            belt_at(world, segment_pos)
                .and_then(|b| as_belt(&b).map(|r| r.lock_chain().index))
                .unwrap_or(0)
        };
        let center = seg_index as f32 + 0.5;
        let inv = ctrl.lock_inventory();
        inv.items.iter().any(|t| {
            !t.stack.is_empty() && (t.belt_position - center).abs() <= 0.45 && pred(&t.stack)
        })
    }

    fn set_casing_type(&self, world: &Arc<World>, casing: Casing) {
        let current = self.lock_casing();
        if *current == casing {
            return;
        }
        let old = *current;
        drop(current);
        let state = self.state(world);
        let should = casing != Casing::None;
        if old != Casing::None
            && let Some(casing_block) = Block::from_registry_key(if old == Casing::Andesite {
                "create:andesite_casing"
            } else {
                "create:brass_casing"
            })
        {
            world.destroyed_block_effect(
                &self.position,
                casing_block.default_state.id,
                Block::AIR.default_state.id,
                None,
            );
        }
        if (mods::state_prop(state, "casing") == Some("true")) != should
            && let Some(next) = with(
                world.get_block(&self.position),
                state,
                "casing",
                if should { "true" } else { "false" },
            )
        {
            kinetics::switch_to_block_state(world, &self.position, next);
        }
        *self.lock_casing() = casing;
        self.send_data(world);
    }
}

impl TransportedEntityInfo {
    const fn new(at: BlockPos, state: BlockStateId) -> Self {
        Self {
            ticks_since_last_collision: 0,
            last_collided_pos: at,
            last_collided_state: state,
        }
    }

    const fn refresh(&mut self, at: BlockPos, state: BlockStateId) {
        self.ticks_since_last_collision = 0;
        self.last_collided_pos = at;
        self.last_collided_state = state;
    }
}

/// A living thing on a belt is slowed, so it does not walk off on its own.
fn slow_down(entity: &Arc<dyn EntityBase>) {
    if let Some(living) = entity.get_living_entity() {
        living.add_effect(Effect {
            effect_type: &StatusEffect::SLOWNESS,
            duration: 10,
            amplifier: 1,
            ambient: false,
            show_particles: false,
            show_icon: false,
            blend: false,
        });
    }
}

/// `transportEntity`'s `onSlope`: the segment rises or falls under the
/// passenger; the halves of the end segments count from where it stands.
fn on_slope(part: Part, slope: Slope, relative_y: f64) -> bool {
    const TOP: f64 = 0.8125;
    let upper_end = if slope == Slope::Upward {
        Part::End
    } else {
        Part::Start
    };
    let lower_end = if slope == Slope::Upward {
        Part::Start
    } else {
        Part::End
    };
    part == Part::Middle
        || part == Part::Pulley
        || (part == upper_end && relative_y < TOP)
        || (part == lower_end && relative_y > TOP)
}

/// `BeltMovementHandler.isRidingOrBeingRiddenBy`: `other` rides `entity`
/// or one of its passengers.
fn rides(entity: &crate::entity::Entity, other: &Arc<dyn EntityBase>) -> bool {
    let passengers = entity
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    passengers.iter().any(|passenger| {
        passenger.get_entity().entity_id == other.get_entity().entity_id
            || rides(passenger.get_entity(), other)
    })
}

/// `BeltMovementHandler.canBeTransported`: alive, and not a sneaking player.
fn can_be_transported(entity: &Arc<dyn EntityBase>) -> bool {
    entity.get_entity().is_alive()
        && !entity
            .get_player()
            .is_some_and(|player| player.get_entity().is_sneaking())
}

/// `BeltBlock.initBelt`: the chain the segment at `position` is in is
/// found and set on every segment of it; a belt of one segment is no belt.
fn init_belt(world: &Arc<World>, position: &BlockPos) {
    let mut current = *position;
    for _ in 0..1000 {
        if world.get_block(&current).name != "create:belt" {
            world.break_block(position, None, BlockFlags::NOTIFY_ALL);
            return;
        }
        let Some(next) = next_segment_position(world, &current, false) else {
            break;
        };
        if !world.level.is_chunk_loaded(&next.chunk_position()) {
            return;
        }
        current = next;
    }
    let chain = belt_chain(world, &current);
    if chain.len() < 2 {
        world.break_block(&current, None, BlockFlags::NOTIFY_ALL);
        return;
    }
    for (index, at) in chain.iter().enumerate() {
        let Some(entity) = belt_at(world, at) else {
            world.break_block(&current, None, BlockFlags::NOTIFY_ALL);
            return;
        };
        let Some(belt) = as_belt(&entity) else {
            world.break_block(&current, None, BlockFlags::NOTIFY_ALL);
            return;
        };
        let mut link = belt.lock_chain();
        link.controller = Some(current);
        link.length = chain.len() as i32;
        link.index = index as i32;
        drop(link);
        world.update_block_entity(&entity);
        kinetics::attach_now(world, at);
        if index == 0 {
            let mut inventory = belt.lock_inventory();
            if !can_transport(world.get_block_state_id(at)) {
                belt.eject_all(world, &mut inventory);
            }
        }
    }
}

impl BeltBlockEntity {
    /// `ejectAll`: everything on the belt leaves where it is.
    fn eject_all(&self, world: &Arc<World>, inventory: &mut BeltInventory) {
        for item in &inventory.items {
            self.eject(world, item);
        }
        inventory.items.clear();
    }
}

/// `NbtUtils.writeBlockPos` (1.21.1 `IntArrayTag([x, y, z])`).
pub(in crate::mods::create) fn write_block_pos(at: BlockPos, key: &str, nbt: &mut NbtCompound) {
    nbt.put(key, NbtTag::IntArray(vec![at.0.x, at.0.y, at.0.z]));
}

/// `NBTHelper.readBlockPos`: 1.21.1 `[x, y, z]` int array, or the older
/// `{X, Y, Z}` compound.
pub(in crate::mods::create) fn read_block_pos(nbt: &NbtCompound, key: &str) -> Option<BlockPos> {
    if let Some([x, y, z]) = nbt.get_int_array(key) {
        return Some(BlockPos::new(*x, *y, *z));
    }
    let compound = nbt.get_compound(key)?;
    Some(BlockPos::new(
        compound.get_int("X")?,
        compound.get_int("Y")?,
        compound.get_int("Z")?,
    ))
}

impl KineticEntity for BeltBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }
}

impl BlockEntity for BeltBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick_belt(world);
    }

    /// `destroy`: a controller gives up what is on its belt, and the
    /// segment leaves its network.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        if self.is_controller() {
            let mut inventory = self.lock_inventory();
            self.eject_all(world, &mut inventory);
        }
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let (controller, is_controller, length, index) = {
            let chain = self.lock_chain();
            (
                chain.controller,
                chain.controller == Some(self.position),
                chain.length,
                chain.index,
            )
        };
        if let Some(controller) = controller {
            write_block_pos(controller, "Controller", nbt);
        }
        nbt.put_bool("IsController", is_controller);
        nbt.put_int("Length", length);
        nbt.put_int("Index", index);
        nbt.put_string(
            "Casing",
            match *self.lock_casing() {
                Casing::None => "NONE",
                Casing::Andesite => "ANDESITE",
                Casing::Brass => "BRASS",
            }
            .to_owned(),
        );
        nbt.put_bool("Covered", self.covered.load(Ordering::Relaxed));
        if let Some(dye) = *self.lock_color() {
            nbt.put_string("Dye", dye.to_ascii_uppercase());
        }
        if self.is_controller() {
            nbt.put_compound("Inventory", self.lock_inventory().nbt());
        }
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        BELT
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

/// `BeltBlockEntity.getMovementFacing` at `position`, if a belt stands there.
pub(in crate::mods::create) fn movement_facing_at(
    world: &Arc<World>,
    position: &BlockPos,
) -> Option<BlockDirection> {
    let entity = belt_at(world, position)?;
    Some(as_belt(&entity)?.movement_facing(world))
}

/// `DirectBeltInputBehaviour.canSupportBeltFunnels`: whether a belt funnel may
/// sit on top of `position` (depots, or belts handled by `can_transport`).
pub(in crate::mods::create) fn can_support_belt_funnels(
    world: &World,
    position: &BlockPos,
) -> bool {
    depot::depot_at(world, position).is_some()
}

/// `BeltPoint.keepAlive`: locks the first item on the belt segment at
/// `position` for one tick so a mechanical arm reaching for it does not miss.
pub(in crate::mods::create) fn lock_item_at_segment(world: &World, position: &BlockPos) {
    let Some(entity) = belt_at(world, position) else {
        return;
    };
    let Some(belt) = as_belt(&entity) else {
        return;
    };
    let offset = belt.lock_chain().index;
    let Some(ctrl_entity) = belt_at(world, &belt.controller()) else {
        return;
    };
    let Some(controller) = as_belt(&ctrl_entity) else {
        return;
    };
    let min = offset as f32;
    let max = (offset + 1) as f32;
    let mut inventory = controller.lock_inventory();
    if let Some(item) = inventory
        .items
        .iter_mut()
        .find(|item| !item.removed && item.belt_position > min && item.belt_position <= max)
    {
        item.locked_externally = true;
    }
}

/// `ItemHandlerBeltSegment`: 1-slot item handler for a single belt segment.
struct BeltSegmentHandler {
    world: Arc<World>,
    segment_entity: Arc<dyn BlockEntity>,
    controller_entity: Arc<dyn BlockEntity>,
    offset: i32,
}

impl ItemHandler for BeltSegmentHandler {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, _slot: usize) -> ItemStack {
        let Some(controller) = as_belt(&self.controller_entity) else {
            return ItemStack::EMPTY.clone();
        };
        let min = self.offset as f32;
        let max = (self.offset + 1) as f32;
        let inventory = controller.lock_inventory();
        inventory
            .items
            .iter()
            .find(|item| !item.removed && item.belt_position > min && item.belt_position <= max)
            .map_or_else(|| ItemStack::EMPTY.clone(), |item| item.stack.clone())
    }

    fn insert(&self, _slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if stack.is_empty() {
            return ItemStack::EMPTY.clone();
        }
        let (Some(segment), Some(controller)) = (
            as_belt(&self.segment_entity),
            as_belt(&self.controller_entity),
        ) else {
            return stack.clone();
        };
        let mut inventory = controller.lock_inventory();
        if !inventory.can_insert_at_from_side(segment, &self.world, self.offset, BlockDirection::Up)
        {
            return stack.clone();
        }
        let max = stack.get_max_stack_size();
        let accepted = stack.item_count.min(max);
        let remainder = stack.copy_with_count(stack.item_count - accepted);
        if !simulate {
            let mut new_stack = TransportedItemStack::new(stack.copy_with_count(accepted));
            new_stack.inserted_at = self.offset;
            new_stack.belt_position = self.offset as f32
                + 0.5
                + if inventory.movement_positive {
                    -1.0
                } else {
                    1.0
                } / 16.0;
            new_stack.prev_belt_position = new_stack.belt_position;
            inventory.to_insert.push(new_stack);
            drop(inventory);
            controller.send_data(&self.world);
        }
        remainder
    }

    fn extract(&self, _slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let Some(controller) = as_belt(&self.controller_entity) else {
            return ItemStack::EMPTY.clone();
        };
        let min = self.offset as f32;
        let max = (self.offset + 1) as f32;
        let mut inventory = controller.lock_inventory();
        let Some(item) = inventory
            .items
            .iter_mut()
            .find(|item| !item.removed && item.belt_position > min && item.belt_position <= max)
        else {
            return ItemStack::EMPTY.clone();
        };
        let taken = amount.min(item.stack.item_count);
        let extracted = item.stack.copy_with_count(taken);
        if !simulate {
            item.stack.decrement(taken);
            if item.stack.is_empty() {
                item.removed = true;
            }
            drop(inventory);
            controller.send_data(&self.world);
        }
        extracted
    }

    fn slot_limit(&self, slot: usize) -> u8 {
        let held = self.stack_in_slot(slot);
        if held.is_empty() {
            64
        } else {
            held.get_max_stack_size()
        }
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

/// `BeltBlockEntity`'s `ItemHandlerBeltSegment` at `position`, when the belt
/// segment can carry items.
pub(in crate::mods::create) fn segment_handler(
    world: &Arc<World>,
    position: &BlockPos,
) -> Option<inventory::Handler> {
    if !can_transport(world.get_block_state_id(position)) {
        return None;
    }
    let segment_entity = belt_at(world, position)?;
    let belt = as_belt(&segment_entity)?;
    let offset = belt.lock_chain().index;
    let controller_entity = belt_at(world, &belt.controller())?;
    Some(Arc::new(BeltSegmentHandler {
        world: Arc::clone(world),
        segment_entity,
        controller_entity,
        offset,
    }))
}

/// `DirectBeltInputBehaviour.get`: the block entity at `position` that
/// takes what a belt hands on, if any: a belt, a crushing wheel's
/// controller, a depot, a chute or an upward collecting funnel.
pub fn direct_input_at(world: &Arc<World>, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
    belt_at(world, position)
        .or_else(|| crusher::controller_at(world, position))
        .or_else(|| depot::depot_at(world, position).map(|depot| depot as Arc<dyn BlockEntity>))
        .or_else(|| chute::chute_at(world, position).map(|chute| chute as Arc<dyn BlockEntity>))
        .or_else(|| funnel::funnel_at(world, position).map(|funnel| funnel as Arc<dyn BlockEntity>))
        .or_else(|| {
            super::machines::millstone::millstone_at(world, position)
                .map(|millstone| millstone as Arc<dyn BlockEntity>)
        })
        .or_else(|| {
            super::machines::basin::basin_at(world, position)
                .map(|basin| basin as Arc<dyn BlockEntity>)
        })
        .or_else(|| {
            crate::mods::create::logistics::ejector::ejector_at(world, position)
                .map(|ejector| ejector as Arc<dyn BlockEntity>)
        })
        .or_else(|| {
            crate::mods::create::fluids::processing::drain_at(world, position)
                .map(|drain| drain as Arc<dyn BlockEntity>)
        })
}

/// `canInsertFromSide` of the input at `entity`.
pub fn can_insert_from_side(
    entity: &Arc<dyn BlockEntity>,
    world: &Arc<World>,
    side: BlockDirection,
) -> bool {
    if let Some(crusher) = crusher::as_controller(entity) {
        return crusher.takes_from_side(world, side);
    }
    if let Some(depot) = depot::as_depot(entity) {
        return !depot.is_occupied();
    }
    if let Some(chute) = chute::as_chute(entity) {
        return chute.can_pick_up();
    }
    if let Some(funnel) = funnel::as_funnel(entity) {
        return funnel.supports_direct_belt_input(world);
    }
    if entity
        .as_any()
        .is::<super::machines::millstone::MillstoneBlockEntity>()
        || entity
            .as_any()
            .is::<super::machines::basin::BasinBlockEntity>()
    {
        return true;
    }
    if let Some(ejector) = entity
        .as_any()
        .downcast_ref::<crate::mods::create::logistics::ejector::EjectorBlockEntity>(
    ) {
        return ejector.can_accept_item();
    }
    if let Some(drain) = entity
        .as_any()
        .downcast_ref::<crate::mods::create::fluids::processing::ItemDrainBlockEntity>(
    ) {
        return drain.can_accept_item();
    }
    let Some(belt) = as_belt(entity) else {
        return false;
    };
    belt.speed() != 0.0
        && !matches!(slope(belt.state(world)), Slope::Sideways | Slope::Vertical)
        && belt.movement_facing(world) != side.opposite()
}

/// `DirectBeltInputBehaviour.isOccupied`: whether `entity` cannot take another
/// stack from `side` right now.
pub(in crate::mods::create) fn is_occupied(
    entity: &Arc<dyn BlockEntity>,
    world: &Arc<World>,
    side: BlockDirection,
) -> bool {
    if let Some(depot) = depot::as_depot(entity) {
        return depot.is_occupied();
    }
    if let Some(belt) = as_belt(entity) {
        return belt.is_segment_occupied(world, side);
    }
    false
}

/// `handleInsertion` of the input at `entity`: what did not go onto the belt.
fn handle_insertion(
    entity: &Arc<dyn BlockEntity>,
    world: &Arc<World>,
    transported: &mut TransportedItemStack,
    side: BlockDirection,
    simulate: bool,
) -> ItemStack {
    if let Some(crusher) = crusher::as_controller(entity) {
        return crusher.insert_stack(world, &transported.stack, simulate);
    }
    if let Some(depot) = depot::as_depot(entity) {
        return depot.try_inserting_from_side(transported, side, simulate);
    }
    if let Some(chute) = chute::as_chute(entity) {
        return chute.insert(0, &transported.stack, simulate);
    }
    if let Some(funnel) = funnel::as_funnel(entity) {
        return funnel.handle_direct_belt_input(world, &transported.stack, simulate);
    }
    if let Some(millstone) = entity
        .as_any()
        .downcast_ref::<super::machines::millstone::MillstoneBlockEntity>()
    {
        return inventory::insert_stacked(millstone, &transported.stack, simulate);
    }
    if let Some(basin) = entity
        .as_any()
        .downcast_ref::<super::machines::basin::BasinBlockEntity>()
    {
        return inventory::insert_stacked(basin, &transported.stack, simulate);
    }
    if let Some(ejector) = entity
        .as_any()
        .downcast_ref::<crate::mods::create::logistics::ejector::EjectorBlockEntity>(
    ) {
        return ejector.insert_direct(world, &transported.stack, simulate);
    }
    if let Some(drain) = entity
        .as_any()
        .downcast_ref::<crate::mods::create::fluids::processing::ItemDrainBlockEntity>(
    ) {
        return drain.insert_direct(world, &transported.stack, side.opposite(), simulate);
    }
    match as_belt(entity) {
        Some(belt) => belt.try_inserting_from_side(world, transported, side, simulate),
        None => transported.stack.clone(),
    }
}

/// `DirectBeltInputBehaviour.handleInsertion` of the input at `entity` for
/// a stack, with optional simulation.
pub(in crate::mods::create) fn handle_insertion_stack(
    entity: &Arc<dyn BlockEntity>,
    world: &Arc<World>,
    stack: &ItemStack,
    side: BlockDirection,
    simulate: bool,
) -> ItemStack {
    handle_insertion(
        entity,
        world,
        &mut TransportedItemStack::new(stack.clone()),
        side,
        simulate,
    )
}

/// `DirectBeltInputBehaviour.handleInsertion` of the input at `entity` for
/// a stack: what did not go onto the belt.
pub fn insert_from_side(
    entity: &Arc<dyn BlockEntity>,
    world: &Arc<World>,
    stack: &ItemStack,
    side: BlockDirection,
) -> ItemStack {
    handle_insertion_stack(entity, world, stack, side, false)
}

/// Whether two belts belong to one chain.
pub fn same_controller(from: &Arc<dyn BlockEntity>, to: &Arc<dyn BlockEntity>) -> bool {
    let (Some(from), Some(to)) = (as_belt(from), as_belt(to)) else {
        return false;
    };
    let (from, to) = (from.lock_chain().controller, to.lock_chain().controller);
    from.is_some() && from == to
}

/// Applies an andesite or brass casing to the belt segment at `position` if uncased.
pub(in crate::mods::create) fn set_casing_at(world: &Arc<World>, position: &BlockPos, brass: bool) {
    let Some(entity) = belt_at(world, position) else {
        return;
    };
    let Some(belt) = as_belt(&entity) else {
        return;
    };
    let current = *belt.lock_casing();
    if current == Casing::None {
        belt.set_casing_type(
            world,
            if brass {
                Casing::Brass
            } else {
                Casing::Andesite
            },
        );
    }
}

/// Create's `BeltBlock`.
pub struct BeltBlock;

impl BlockMetadata for BeltBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:belt"])
    }
}

impl BlockBehaviour for BeltBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `updateShape` with the block above: a belt in a casing is covered
    /// by what stands on it, and side belts refresh any tunnel sitting above.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        crate::mods::create::logistics::tunnel::refresh_at(args.world, &args.position.up());
        let state = args.world.get_block_state_id(args.position);
        if mods::state_prop(state, "casing") != Some("true") || slope(state) != Slope::Horizontal {
            return;
        }
        let covering = is_block_covering_belt(args.world, &args.position.up());
        if let Some(entity) = belt_at(args.world, args.position)
            && let Some(belt) = as_belt(&entity)
            && belt.covered.swap(covering, Ordering::Relaxed) != covering
        {
            args.world.update_block_entity(&entity);
        }
    }

    /// `useItemOn`: a dye colours the belt, a shaft makes a pulley of a
    /// middle segment, a casing covers it, a wrench takes either off, and
    /// an empty hand takes what lies on the segment.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        let Some(entity) = belt_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(belt) = as_belt(&entity) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if args.player.get_entity().is_sneaking() || !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let held = &*args.item_stack;
        let dye = dye_colour(held);
        let wrench = wrench::is_wrench(held);
        let empty = held.is_empty();
        let shaft = is_item(held, "create:shaft");
        let casing = if is_item(held, "create:brass_casing") {
            Some(Casing::Brass)
        } else if is_item(held, "create:andesite_casing") {
            Some(Casing::Andesite)
        } else {
            None
        };
        if let Some(dye) = dye {
            return if belt.apply_color(args.world, Some(dye)) {
                BlockActionResult::Success
            } else {
                BlockActionResult::PassToDefaultBlockAction
            };
        }
        if wrench {
            return wrench_on(args.world, belt, args.player, state);
        }
        if empty {
            return take_items(args.world, belt, args.player);
        }
        if shaft {
            if part(state) != Part::Middle {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if args.player.gamemode.load() != GameMode::Creative {
                args.item_stack.decrement(1);
            }
            if let Some(next) = with(args.block, state, "part", "pulley") {
                kinetics::switch_to_block_state(args.world, args.position, next);
            }
            return BlockActionResult::Success;
        }
        if let Some(casing) = casing {
            belt.set_casing_type(args.world, casing);
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `onRemove`: the rest of the belt goes with the segment, leaving the
    /// shafts of its pulleys.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        on_remove(args.world, args.position, args.old_state_id, args.moved);
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// `BeltBlock.isBlockCoveringBelt`.
fn is_block_covering_belt(world: &Arc<World>, position: &BlockPos) -> bool {
    let (block, state) = world.get_block_and_state(position);
    let Some(bounds) = state.get_block_collision_shapes_at(position).next() else {
        return false;
    };
    block.name != "create:crushing_wheel_controller"
        && !(funnel::is_funnel(state.id)
            && funnel::funnel_facing(state.id) != Some(BlockDirection::Up))
        && !matches!(block.name, "create:andesite_tunnel" | "create:brass_tunnel")
        && bounds.max.x - bounds.min.x >= 0.5
        && bounds.max.z - bounds.min.z >= 0.5
        && bounds.min.y <= f64::from(position.0.y)
}

/// `BeltBlock.onRemove`: the segments next to this one go too, leaving
/// their pulleys' shafts.
fn on_remove(world: &Arc<World>, position: &BlockPos, old_state: BlockStateId, moved: bool) {
    if moved || Block::from_state_id(old_state).name != "create:belt" {
        return;
    }
    for forward in [true, false] {
        let Some(next) = next_segment_position_of(position, old_state, forward) else {
            continue;
        };
        let (block, state) = world.get_block_and_state(&next);
        if block.name != "create:belt" {
            continue;
        }
        let has_pulley = part(state.id) != Part::Middle;
        if let Some(entity) = belt_at(world, &next)
            && let Some(belt) = as_belt(&entity)
            && belt.is_controller()
        {
            let mut inventory = belt.lock_inventory();
            belt.eject_all(world, &mut inventory);
        }
        world.remove_block_entity(&next);
        let replacement = if has_pulley {
            mods::state_with(
                Block::from_registry_key("create:shaft").unwrap_or(&Block::AIR),
                &[
                    ("axis", axis_name(axis(state.id))),
                    ("waterlogged", "false"),
                ],
            )
            .map_or(Block::AIR.default_state.id, |shaft| shaft.id)
        } else {
            Block::AIR.default_state.id
        };
        world.set_block_state(&next, replacement, BlockFlags::NOTIFY_ALL);
        world.destroyed_block_effect(&next, state.id, replacement, None);
    }
}

/// `nextSegmentPosition` of a state that is gone from its position.
fn next_segment_position_of(
    position: &BlockPos,
    state: BlockStateId,
    forward: bool,
) -> Option<BlockPos> {
    let direction = facing(state)?;
    let slope = slope(state);
    let part = part(state);
    let offset = if forward { 1 } else { -1 };
    if (part == Part::End && forward) || (part == Part::Start && !forward) {
        return None;
    }
    if slope == Slope::Vertical {
        let up = axis_step(direction) > 0;
        return Some(position.up_height(if up { offset } else { -offset }));
    }
    let next = position.offset(direction.to_offset() * offset);
    Some(match slope {
        Slope::Upward => next.up_height(offset),
        Slope::Downward => next.up_height(-offset),
        _ => next,
    })
}

/// `onWrenched` and `useWrench`: a casing comes off, a pulley becomes a
/// plain segment and gives its shaft.
fn wrench_on(
    world: &Arc<World>,
    belt: &BeltBlockEntity,
    player: &Player,
    state: BlockStateId,
) -> BlockActionResult {
    if mods::state_prop(state, "casing") == Some("true") {
        belt.set_casing_type(world, Casing::None);
        return BlockActionResult::Success;
    }
    if part(state) == Part::Pulley {
        if let Some(next) = with(
            world.get_block(&belt.get_position()),
            state,
            "part",
            "middle",
        ) {
            kinetics::switch_to_block_state(world, &belt.get_position(), next);
        }
        if player.gamemode.load() != GameMode::Creative
            && let Some(shaft) = Block::from_registry_key("create:shaft").map(|block| block.item_id)
            && let Some(item) = pumpkin_data::item::Item::from_id(shaft)
        {
            offer_or_drop_stack(player, ItemStack::new(1, item));
        }
        return BlockActionResult::Success;
    }
    BlockActionResult::Pass
}

/// `useItemOn` with nothing in the hand: what lies on the segment goes to
/// the player.
fn take_items(world: &Arc<World>, belt: &BeltBlockEntity, player: &Player) -> BlockActionResult {
    let Some(controller) = belt_at(world, &belt.controller()) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let Some(controller) = as_belt(&controller) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let index = belt.lock_chain().index;
    let mut taken = false;
    controller.apply_to_each_within(index as f32 + 0.5, 0.55, &mut |item| {
        offer_or_drop_stack(player, item.stack.clone());
        taken = true;
        true
    });
    if taken {
        let at = belt.get_position().to_centered_f64();
        world.play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Players,
            &at,
            0.2,
            1.0 + rand::random::<f32>(),
        );
        controller.send_data(world);
    }
    if taken {
        BlockActionResult::Success
    } else {
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// `BeltConnectorItem`, the belt's item: a belt is laid between two shafts.
pub struct BeltConnectorItem;

impl ItemMetadata for BeltConnectorItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[CONNECTOR])
    }
}

impl ItemBehaviour for BeltConnectorItem {
    /// `useOn`: the first shaft is remembered on the stack, the second gets
    /// the belt between them; sneaking forgets the first.
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        let entity = player.get_entity();
        if entity.is_sneaking() {
            clear_first_shaft(item);
            return BlockActionResult::SuccessServer;
        }
        let world = player.world();
        // A first shaft that no longer holds a shaft, or lies too far off, is forgotten.
        let first = first_shaft_of(item).filter(|first| {
            is_shaft(world.get_block(first)) && within(*first, &location, MAX_LENGTH * 2)
        });
        if first.is_none() {
            clear_first_shaft(item);
        }
        if !is_shaft(world.get_block(&location)) {
            return BlockActionResult::Fail;
        }
        let Some(first) = first else {
            // Without the component the client has no first shaft to draw its outline to.
            if belt_first_shaft_type().is_none() {
                return BlockActionResult::Fail;
            }
            set_first_shaft(item, location);
            player.set_item_cooldown(item.item.registry_key, FIRST_SHAFT_COOLDOWN);
            return BlockActionResult::SuccessServer;
        };
        if !can_connect(&world, &first, &location) {
            return BlockActionResult::Fail;
        }
        if first != location {
            create_belts(&world, first, location);
            if player.gamemode.load() != GameMode::Creative {
                item.decrement(1);
            }
        }
        if !item.is_empty() {
            clear_first_shaft(item);
            player.set_item_cooldown(item.item.registry_key, FIRST_SHAFT_COOLDOWN);
        }
        BlockActionResult::SuccessServer
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// `BlockPos.closerThan` by a whole distance.
fn within(from: BlockPos, to: &BlockPos, distance: i32) -> bool {
    from.squared_distance(to) < distance * distance
}

const fn signum(value: i32) -> i32 {
    if value < 0 {
        -1
    } else if value > 0 {
        1
    } else {
        0
    }
}

const fn choose(axis: Axis, x: i32, y: i32, z: i32) -> i32 {
    match axis {
        Axis::X => x,
        Axis::Y => y,
        Axis::Z => z,
    }
}

/// `BeltConnectorItem.canConnect`.
fn can_connect(world: &Arc<World>, first: &BlockPos, second: &BlockPos) -> bool {
    if !within(*first, second, MAX_LENGTH) {
        return false;
    }
    let (first_block, first_state) = world.get_block_and_state(first);
    let (second_block, second_state) = world.get_block_and_state(second);
    if !is_shaft(first_block) || !is_shaft(second_block) {
        return false;
    }
    let shaft_axis = axis_of(first_state.id);
    let diff = second.0.sub(&first.0);
    let (x, y, z) = (diff.x, diff.y, diff.z);
    let sames = i32::from(x.abs() == y.abs())
        + i32::from(y.abs() == z.abs())
        + i32::from(z.abs() == x.abs());
    if choose(shaft_axis, x, y, z) != 0
        || sames != 1
        || shaft_axis != axis_of(second_state.id)
        || (shaft_axis == Axis::Y && x != 0 && z != 0)
    {
        return false;
    }
    let Some(first_entity) = kinetics::at(world, first) else {
        return false;
    };
    let Some(second_entity) = kinetics::at(world, second) else {
        return false;
    };
    let speed1 = kinetics::theoretical_speed(&first_entity).unwrap_or(0.0);
    let speed2 = kinetics::theoretical_speed(&second_entity).unwrap_or(0.0);
    if speed1.signum() != speed2.signum() && speed1 != 0.0 && speed2 != 0.0 {
        return false;
    }
    let step = Vector3::new(signum(x), signum(y), signum(z));
    let mut current = first.offset(step);
    for _ in 0..1000 {
        if current == *second {
            return true;
        }
        let (block, state) = world.get_block_and_state(&current);
        if !(is_shaft(block) && axis_of(state.id) == shaft_axis || state.replaceable()) {
            return false;
        }
        current = current.offset(step);
    }
    false
}

/// `BeltConnectorItem.createBelts`.
pub(crate) fn create_belts(world: &Arc<World>, start: BlockPos, end: BlockPos) {
    let mut slope = if end.0.y == start.0.y {
        Slope::Horizontal
    } else if end.0.x == start.0.x && end.0.z == start.0.z {
        Slope::Vertical
    } else if end.0.y > start.0.y {
        Slope::Upward
    } else {
        Slope::Downward
    };
    let diff = end.0.sub(&start.0);
    let belt_axis = if start.0.x == end.0.x {
        Axis::Z
    } else {
        Axis::X
    };
    let mut facing = direction_on(
        belt_axis,
        if diff.x == 0 && diff.z == 0 {
            diff.y > 0
        } else {
            choose(belt_axis, diff.x, 0, diff.z) > 0
        },
    );
    let (_, first_state) = world.get_block_and_state(&start);
    if diff.x == diff.z {
        let first_axis = axis_of(first_state.id);
        facing = direction_on(
            if first_axis == Axis::X {
                Axis::Z
            } else {
                Axis::X
            },
            true,
        );
    }
    let Some(belt) = Block::from_registry_key("create:belt") else {
        return;
    };
    let positions = chain_between(start, end, slope, facing);
    let mut failed = false;
    for at in &positions {
        let (block, state) = world.get_block_and_state(at);
        if state.hardness == -1.0 {
            failed = true;
            break;
        }
        let part = if *at == start {
            Part::Start
        } else if *at == end {
            Part::End
        } else {
            Part::Middle
        };
        let pulley = is_shaft(block);
        let part = if part == Part::Middle && pulley {
            Part::Pulley
        } else {
            part
        };
        if pulley && axis_of(state.id) == Axis::Y {
            slope = Slope::Sideways;
        }
        if !state.replaceable() {
            world.break_block(at, None, BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS);
        }
        if let Some(next) = mods::state_with(
            belt,
            &[
                ("slope", slope_name(slope)),
                ("part", part_name(part)),
                ("facing", direction_name(facing)),
                ("casing", "false"),
                ("waterlogged", "false"),
            ],
        ) {
            kinetics::switch_to_block_state(world, at, next.id);
        }
    }
    if failed {
        for at in &positions {
            if world.get_block(at).name == "create:belt" {
                world.break_block(at, None, BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS);
            }
        }
    }
}

/// `getBeltChainBetween`.
fn chain_between(
    start: BlockPos,
    end: BlockPos,
    slope: Slope,
    direction: BlockDirection,
) -> Vec<BlockPos> {
    let mut positions = vec![start];
    let mut current = start;
    for _ in 0..1000 {
        current = if slope == Slope::Vertical {
            current.up_height(axis_step(direction))
        } else {
            let next = current.offset(direction.to_offset());
            match slope {
                Slope::Upward => next.up(),
                Slope::Downward => next.down(),
                _ => next,
            }
        };
        if current == end {
            break;
        }
        positions.push(current);
    }
    positions.push(end);
    positions
}

const fn slope_name(slope: Slope) -> &'static str {
    match slope {
        Slope::Horizontal => "horizontal",
        Slope::Upward => "upward",
        Slope::Downward => "downward",
        Slope::Vertical => "vertical",
        Slope::Sideways => "sideways",
    }
}

const fn part_name(part: Part) -> &'static str {
    match part {
        Part::Start => "start",
        Part::Middle => "middle",
        Part::End => "end",
        Part::Pulley => "pulley",
    }
}

#[cfg(test)]
mod tests {
    use super::{BeltBlockEntity, BeltInventory, Casing, TransportedItemStack};
    use crate::block::entities::BlockEntity;
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;
    use pumpkin_nbt::compound::NbtCompound;
    use pumpkin_util::math::position::BlockPos;

    #[test]
    fn belt_inventory_nbt_flushes_pending_inserts_and_removals() {
        let mut inventory = BeltInventory::default();
        let mut removed = TransportedItemStack::new(ItemStack::new(1, &Item::DIRT));
        removed.removed = true;
        inventory.items.push(removed);
        inventory
            .to_insert
            .push(TransportedItemStack::new(ItemStack::new(2, &Item::STONE)));

        let nbt = inventory.nbt();
        let items = nbt.get_list("Items");
        assert!(items.is_some_and(|list| list.len() == 1));
        assert!(inventory.to_insert.is_empty());
        assert_eq!(inventory.items.len(), 1);
    }

    #[test]
    fn belt_nbt_writes_uppercase_enums_and_int_array_controller() {
        let pos = BlockPos::new(1, 64, 2);
        let belt = BeltBlockEntity::new(pos);
        let mut chain = belt.lock_chain();
        chain.controller = Some(BlockPos::new(1, 64, 0));
        chain.length = 3;
        chain.index = 2;
        drop(chain);
        *belt.lock_casing() = Casing::Brass;
        *belt.lock_color() = Some("red");

        let mut nbt = NbtCompound::new();
        belt.write_nbt(&mut nbt);
        assert_eq!(nbt.get_string("Casing"), Some("BRASS"));
        assert_eq!(nbt.get_string("Dye"), Some("RED"));
        assert_eq!(nbt.get_int_array("Controller"), Some(&[1, 64, 0][..]));
        let read_back = BeltBlockEntity::read(&nbt, pos);
        assert_eq!(
            read_back.lock_chain().controller,
            Some(BlockPos::new(1, 64, 0))
        );
        assert_eq!(*read_back.lock_casing(), Casing::Brass);
        assert_eq!(*read_back.lock_color(), Some("red"));
    }
}
