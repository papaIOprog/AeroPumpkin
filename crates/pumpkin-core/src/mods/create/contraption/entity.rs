//! Create's `ControlledContraptionEntity` (`create:stationary_contraption`)
//! and `BearingContraption`.
//!
//! A bearing's moving contraption is an entity of its own, not a physics
//! sub-level: the client's bearing attaches to it by `ControllerRelative`,
//! turns it at the bearing's exact angle and speed, and discards it the
//! moment the bearing breaks or disassembles. `C:` is
//! `com.simibubi.create.content.contraptions`.

use std::any::Any;
use std::sync::{Arc, Mutex, RwLock, Weak};

use pumpkin_data::block_properties::{Axis, ChestLikeProperties, ChestType};
use pumpkin_data::block_rotation::Rotation;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::meta_data_type::MetaDataType;
use pumpkin_data::mods;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data::{TrackedData, TrackedId};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, HorizontalFacingExt};
use pumpkin_inventory::double::DoubleInventory;
use pumpkin_inventory::generic_container_screen_handler::{
    create_generic_3x3, create_generic_9x3, create_generic_9x6,
};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandlerFactory, SharedScreenHandler,
};
use pumpkin_inventory::{Clearable, Inventory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CCustomPayload, Metadata};
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::Hand;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;
use rustc_hash::{FxHashMap, FxHashSet};

use super::gather::Gathered;
use super::{facing_of, transform};
use crate::block::entities::block_entity_from_nbt;
use crate::entity::living::LivingEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::mods::create::kinetics::{self, breaking, saw};
use crate::mods::create::logistics::inventory;
use crate::mods::glue::{GlueEntity, GlueKind, with_glue_by_id};
use crate::mods::packets::read_block_pos;
use crate::net::bedrock::BedrockClient;
use crate::server::Server;
use crate::world::World;
use crate::world::sublevel::attachment;

/// `AllEntityTypes.CONTROLLED_CONTRAPTION`.
pub const CONTRAPTION_ENTITY: &str = "create:stationary_contraption";
/// `AllPackets.CONTRAPTION_STALL`.
const CONTRAPTION_STALL: &str = "create:contraption_stall";
/// `AllPackets.CONTRAPTION_DISASSEMBLE`.
const CONTRAPTION_DISASSEMBLE: &str = "create:contraption_disassemble";
/// `AbstractContraptionEntity.STALLED`: the first synched data entry after
/// vanilla `Entity`'s 0..=7.
const DATA_STALLED: TrackedData = TrackedData::new(TrackedId(8), MetaDataType::BOOLEAN);

/// One block carried by a contraption, relative to its anchor.
struct ContraptionBlock {
    local_pos: BlockPos,
    state_id: BlockStateId,
    /// Full server block entity NBT, restored on disassembly.
    nbt: Option<NbtCompound>,
    /// Client sync tag sent in the spawn packet so client visuals match.
    update_tag: Option<NbtCompound>,
}

/// Which `MovementBehaviour` an actor runs on a contraption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorKind {
    Drill,
    Saw,
    Harvester,
    Plough,
}

impl ActorKind {
    fn from_block(block: &Block) -> Option<Self> {
        match block.name {
            "create:mechanical_drill" => Some(Self::Drill),
            "create:mechanical_saw" => Some(Self::Saw),
            "create:mechanical_harvester" => Some(Self::Harvester),
            "create:mechanical_plough" => Some(Self::Plough),
            _ => None,
        }
    }

    const fn active_offset_scale(self) -> f64 {
        match self {
            Self::Drill | Self::Saw => 0.65,
            Self::Harvester | Self::Plough => 0.45,
        }
    }
}

/// Create's `MovementContext` for one block-breaking actor on a contraption.
struct ActorState {
    local_pos: BlockPos,
    state_id: BlockStateId,
    kind: ActorKind,
    position: Option<Vector3<f64>>,
    motion: Vector3<f64>,
    relative_motion: Vector3<f64>,
    first_movement: bool,
    stall: bool,
    stationary_timer: i32,
    breaker_id: i32,
    breaking_pos: Option<BlockPos>,
    progress: i32,
    ticks_until_next_progress: i32,
}

impl ActorState {
    fn new(local_pos: BlockPos, state_id: BlockStateId, kind: ActorKind) -> Self {
        Self {
            local_pos,
            state_id,
            kind,
            position: None,
            motion: Vector3::new(0.0, 0.0, 0.0),
            relative_motion: Vector3::new(0.0, 0.0, 0.0),
            first_movement: true,
            stall: false,
            stationary_timer: 0,
            breaker_id: breaking::next_breaker_id(),
            breaking_pos: None,
            progress: 0,
            ticks_until_next_progress: 0,
        }
    }
}

/// Create's `StructureTransform`, snapped to the nearest quarter turn on one
/// axis for placing a contraption back into the world.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructureTransform {
    pub offset: BlockPos,
    pub angle: i32,
    pub axis: Axis,
    pub rotation: Rotation,
}

impl StructureTransform {
    /// `StructureTransform(BlockPos, float, float, float)` for a single axis.
    #[must_use]
    pub fn from_angle(offset: BlockPos, axis: Axis, raw_angle: f32) -> Self {
        let mut angle = ((raw_angle / 90.0).round() as i32 * 90) % 360;
        if angle < -90 {
            angle += 360;
        }
        let rotation = match angle {
            -90 | 270 => Rotation::Clockwise90,
            90 => Rotation::CounterClockwise90,
            180 => Rotation::Rotate180,
            _ => Rotation::None,
        };
        Self {
            offset,
            angle,
            axis,
            rotation,
        }
    }

    /// Right-handed quarter turns in `0..4`, as [`transform::state`] takes.
    #[must_use]
    pub const fn turns(self) -> u8 {
        match self.angle {
            90 => 1,
            180 => 2,
            -90 | 270 => 3,
            _ => 0,
        }
    }

    /// `StructureTransform.apply(BlockPos)`.
    #[must_use]
    pub fn apply_pos(self, local: BlockPos) -> BlockPos {
        let centered = Vector3::new(
            f64::from(local.0.x),
            f64::from(local.0.y),
            f64::from(local.0.z),
        );
        let turned = rotate_vec(centered, f64::from(self.angle), self.axis);
        BlockPos(Vector3::new(
            (turned.x + 0.5).floor() as i32 + self.offset.0.x,
            (turned.y + 0.5).floor() as i32 + self.offset.0.y,
            (turned.z + 0.5).floor() as i32 + self.offset.0.z,
        ))
    }

    /// `StructureTransform.apply(Vec3)`.
    #[must_use]
    pub fn apply_vec(self, local: Vector3<f64>) -> Vector3<f64> {
        let half = Vector3::new(0.5, 0.5, 0.5);
        let turned = rotate_vec(local - half, f64::from(self.angle), self.axis) + half;
        Vector3::new(
            turned.x + f64::from(self.offset.0.x),
            turned.y + f64::from(self.offset.0.y),
            turned.z + f64::from(self.offset.0.z),
        )
    }

    /// `StructureTransform.STREAM_CODEC`.
    fn encode(self, out: &mut Vec<u8>) -> bool {
        let axis_ordinal = match self.axis {
            Axis::X => 0,
            Axis::Y => 1,
            Axis::Z => 2,
        };
        let rotation_ordinal = match self.rotation {
            Rotation::None => 0,
            Rotation::Clockwise90 => 1,
            Rotation::Rotate180 => 2,
            Rotation::CounterClockwise90 => 3,
        };
        out.write_i64(self.offset.as_long()).is_ok()
            && out.write_i32(self.angle).is_ok()
            && out.write_bool(true).is_ok()
            && out.write_var_int(&VarInt(axis_ordinal)).is_ok()
            && out.write_bool(true).is_ok()
            && out.write_var_int(&VarInt(rotation_ordinal)).is_ok()
            && out.write_bool(true).is_ok()
            && out.write_var_int(&VarInt(0)).is_ok() // Mirror::NONE
    }
}

/// One mounted container on a contraption (Create's `MountedItemStorage`):
/// collects drops from contraption actors and can be opened live by players
/// while the contraption moves.
struct MountedInventory {
    local_pos: BlockPos,
    title: String,
    open_sound: Sound,
    items: RwLock<Vec<ItemStack>>,
}

/// A chest half's `type` and `facing`, as vanilla's `ChestBlock` keeps them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChestHalf {
    Single,
    Left,
    Right,
}

impl ChestHalf {
    fn from_state(state: BlockStateId) -> Option<(Self, BlockDirection)> {
        let block = Block::from_state_id(state);
        if block == &Block::CHEST || block == &Block::TRAPPED_CHEST {
            let props = ChestLikeProperties::from_state_id(state);
            let half = match props.r#type {
                ChestType::Single => Self::Single,
                ChestType::Left => Self::Left,
                ChestType::Right => Self::Right,
            };
            return Some((half, props.facing.to_block_direction()));
        }
        let props = mods::state_props(state);
        let kind = props.iter().find(|(k, _)| *k == "type")?.1;
        let facing = props
            .iter()
            .find(|(k, _)| *k == "facing")
            .and_then(|(_, v)| super::direction(v))?;
        let half = match kind {
            "single" => Self::Single,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        };
        Some((half, facing))
    }

    /// `ChestBlock.getConnectedDirection`: the way to the other half.
    const fn connected_towards(self, facing: BlockDirection) -> BlockDirection {
        match self {
            Self::Single => facing,
            Self::Left => facing.rotate_clockwise(),
            Self::Right => facing.rotate_counter_clockwise(),
        }
    }

    /// `ChestType.getOpposite`.
    const fn opposite(self) -> Self {
        match self {
            Self::Single => Self::Single,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

impl MountedInventory {
    fn from_inventory(
        local_pos: BlockPos,
        block: &Block,
        inventory: &dyn Inventory,
    ) -> Option<Self> {
        let size = inventory.size();
        if size == 0 {
            return None;
        }
        let slots = (0..size).map(|slot| inventory.get_stack(slot)).collect();
        Some(Self::from_stacks(local_pos, block, slots))
    }

    /// The storage over `slots` of a container made of `block`.
    fn from_stacks(local_pos: BlockPos, block: &Block, slots: Vec<ItemStack>) -> Self {
        let (title, open_sound) = match block.name {
            "barrel" | "minecraft:barrel" => ("Barrel", Sound::BlockBarrelOpen),
            name if name.ends_with("shulker_box") => ("Shulker Box", Sound::BlockShulkerBoxOpen),
            "dispenser" | "minecraft:dispenser" => ("Dispenser", Sound::BlockChestOpen),
            "dropper" | "minecraft:dropper" => ("Dropper", Sound::BlockChestOpen),
            "hopper" | "minecraft:hopper" => ("Hopper", Sound::BlockChestOpen),
            _ => ("Chest", Sound::BlockChestOpen),
        };
        Self {
            local_pos,
            title: title.to_owned(),
            open_sound,
            items: RwLock::new(slots),
        }
    }

    /// Create 6.0.10 `ItemSlots.CODEC`: `{ "size": Int, "items": { "0": ItemStack, ... } }`.
    fn write(&self, nbt: &mut NbtCompound) {
        let items = self
            .items
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("size", items.len() as i32);
        let mut map = NbtCompound::new();
        for (slot, stack) in items.iter().enumerate() {
            if stack.is_empty() {
                continue;
            }
            let mut item = NbtCompound::new();
            stack.write_item_stack(&mut item);
            map.put_compound(&slot.to_string(), item);
        }
        nbt.put_compound("items", map);
    }

    /// Reads Create 6.0.10 `ItemSlots.CODEC` (`{ size, items: { "0": ... } }`)
    /// and falls back to legacy `ItemStackHandler` (`{ Size, Items: [...] }`).
    fn read(local_pos: BlockPos, block: &Block, nbt: &NbtCompound) -> Option<Self> {
        if let Some(raw_size) = nbt.get_int("size")
            && let Ok(size) = usize::try_from(raw_size)
            && size <= 1024
        {
            let mut slots = vec![ItemStack::EMPTY.clone(); size];
            if let Some(items_map) = nbt.get_compound("items") {
                for (slot_key, tag) in &items_map.child_tags {
                    if let Ok(slot) = slot_key.parse::<usize>()
                        && let Some(entry) = slots.get_mut(slot)
                        && let Some(item_nbt) = tag.extract_compound()
                        && let Some(stack) = ItemStack::read_item_stack(item_nbt)
                    {
                        *entry = stack;
                    }
                }
            }
            return Some(Self::from_stacks(local_pos, block, slots));
        }
        let items = inventory::read_stacks(nbt)?;
        Some(Self::from_stacks(local_pos, block, items))
    }

    /// A combined view over this half and the other one, in vanilla's order
    /// (the left half's slots first), as Create's `ChestMountedStorage`
    /// `getHandlerForMenu` opens it; `None` for a single chest or one whose
    /// other half is not on the contraption. The view writes through to both
    /// halves, so what a player moves stays where vanilla keeps it.
    fn with_other_half(
        self: &Arc<Self>,
        other: Arc<Self>,
        half: ChestHalf,
    ) -> Option<Arc<dyn Inventory>> {
        if half == ChestHalf::Single {
            return None;
        }
        // Vanilla: chestType == ChestType.RIGHT ? DoubleBlockProperties.Type.FIRST : SECOND;
        let (left, right) = if half == ChestHalf::Right {
            (Arc::clone(self), other)
        } else {
            (other, Arc::clone(self))
        };
        Some(DoubleInventory::new(left, right))
    }

    /// Inserts as much of `stack` as fits into matching stacks first, then
    /// empty slots; returns whatever did not fit.
    fn insert_stack(&self, mut stack: ItemStack) -> ItemStack {
        if stack.is_empty() {
            return stack;
        }
        let mut items = self
            .items
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in items.iter_mut() {
            if stack.is_empty() {
                return ItemStack::EMPTY.clone();
            }
            if !slot.is_empty() && slot.are_items_and_components_equal(&stack) {
                let space = slot.get_max_stack_size().saturating_sub(slot.item_count);
                let moved = space.min(stack.item_count);
                if moved > 0 {
                    slot.increment(moved);
                    stack.decrement(moved);
                }
            }
        }
        for slot in items.iter_mut() {
            if stack.is_empty() {
                return ItemStack::EMPTY.clone();
            }
            if slot.is_empty() {
                let moved = stack.get_max_stack_size().min(stack.item_count);
                *slot = stack.copy_with_count(moved);
                stack.decrement(moved);
            }
        }
        stack
    }

    fn write_back_to(&self, target: &dyn Inventory) {
        let items = self
            .items
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let limit = items.len().min(target.size());
        for (slot, stack) in items.iter().take(limit).enumerate() {
            target.set_stack(slot, stack.clone());
        }
        target.mark_dirty();
    }

    fn drop_all(&self, world: &Arc<World>, at: BlockPos) {
        let items = self
            .items
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for stack in items.iter() {
            if !stack.is_empty() {
                world.drop_stack_at(
                    at.to_centered_f64(),
                    Vector3::new(0.0, 0.0, 0.0),
                    stack.clone(),
                );
            }
        }
    }
}

impl Inventory for MountedInventory {
    fn size(&self) -> usize {
        self.items
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn is_empty(&self) -> bool {
        self.items
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(ItemStack::is_empty)
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        self.items
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(slot)
            .cloned()
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        let mut items = self
            .items
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        items.get_mut(slot).map_or_else(
            || ItemStack::EMPTY.clone(),
            |entry| std::mem::replace(entry, ItemStack::EMPTY.clone()),
        )
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        let mut items = self
            .items
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        items.get_mut(slot).map_or_else(
            || ItemStack::EMPTY.clone(),
            |entry| {
                if !entry.is_empty() && amount > 0 {
                    entry.split(amount)
                } else {
                    ItemStack::EMPTY.clone()
                }
            },
        )
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        let mut items = self
            .items
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = items.get_mut(slot) {
            *entry = stack;
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clearable for MountedInventory {
    fn clear(&self) {
        let mut items = self
            .items
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in items.iter_mut() {
            *slot = ItemStack::EMPTY.clone();
        }
    }
}

struct MountedScreenFactory {
    inventory: Arc<dyn Inventory>,
    title: String,
}

impl ScreenHandlerFactory for MountedScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let handler = match self.inventory.size() {
            9 => create_generic_3x3(sync_id, player_inventory, self.inventory.clone(), player),
            27 => create_generic_9x3(sync_id, player_inventory, self.inventory.clone(), player),
            54 => create_generic_9x6(sync_id, player_inventory, self.inventory.clone(), player),
            _ => return None,
        };
        Some(Arc::new(Mutex::new(handler)) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::text(self.title.clone())
    }
}

/// Whether `block` mounts as contraption item storage (`create:chest_mounted_storage`,
/// `create:simple_mounted_storage`, dispensers and droppers).
fn is_mountable_storage(block: &Block) -> bool {
    mods::block_has_tag(block, "create:chest_mounted_storage")
        || mods::block_has_tag(block, "create:simple_mounted_storage")
        || matches!(
            block.name,
            "chest"
                | "minecraft:chest"
                | "trapped_chest"
                | "minecraft:trapped_chest"
                | "barrel"
                | "minecraft:barrel"
                | "dispenser"
                | "minecraft:dispenser"
                | "dropper"
                | "minecraft:dropper"
        )
        || block.name.ends_with("shulker_box")
}

/// The `MountedItemStorageType` a container made of `block` mounts as, for a
/// saved storage's `type` (`AllMountedStorageTypes`).
fn mounted_storage_type(block: &Block) -> &'static str {
    if block.name.ends_with("chest") || mods::block_has_tag(block, "create:chest_mounted_storage") {
        "create:chest"
    } else if matches!(
        block.name,
        "dispenser" | "minecraft:dispenser" | "dropper" | "minecraft:dropper"
    ) {
        "create:dispenser"
    } else if block.name.ends_with("shulker_box")
        || block.name.ends_with("barrel")
        || mods::block_has_tag(block, "create:simple_mounted_storage")
    {
        "create:simple"
    } else {
        "create:fallback"
    }
}

fn insert_into_storages(storages: &[Arc<MountedInventory>], mut stack: ItemStack) -> ItemStack {
    for storage in storages {
        if stack.is_empty() {
            return stack;
        }
        stack = storage.insert_stack(stack);
    }
    stack
}

/// Which kind of bearing's contraption an entity carries: the entity it
/// is, the NBT `Contraption`'s `Type` and what else it says of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ContraptionKind {
    /// `create:bearing`, of a mechanical or windmill bearing.
    Bearing,
    /// `create:bearing` in Aeronautics' own entity: the sails a propeller
    /// bearing turns.
    PropellerBearing,
    /// `create:clockwork`: one hand of a clockwork bearing, whose blocks
    /// start `offset` blocks along the bearing's facing.
    Clockwork { hand: ClockHand, offset: i32 },
    /// `create:elevator`: the cabin an elevator pulley hangs, whose blocks
    /// start `initial_offset` below the pulley; the cabin's contact is
    /// `contact_y_offset` above the anchor and looks at `column`.
    Elevator {
        initial_offset: i32,
        column: super::elevator::ColumnCoords,
        contact_y_offset: i32,
        max_contact_y: i32,
        min_contact_y: i32,
    },
}

/// `ClockworkContraption.HandType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClockHand {
    Hour,
    Minute,
}

impl ClockHand {
    /// `NBTHelper.writeEnum`: the enum's own name.
    const fn name(self) -> &'static str {
        match self {
            Self::Hour => "HOUR",
            Self::Minute => "MINUTE",
        }
    }
}

impl ContraptionKind {
    /// `AllContraptionTypes`: the `Type` the clients read.
    const fn type_name(self) -> &'static str {
        match self {
            Self::Bearing | Self::PropellerBearing => "create:bearing",
            Self::Clockwork { .. } => "create:clockwork",
            Self::Elevator { .. } => "create:elevator",
        }
    }

    /// `AllEntityTypes`: the entity a client renders it by.
    const fn entity_type(self) -> &'static str {
        match self {
            Self::PropellerBearing => super::propeller::PROPELLER_CONTRAPTION_ENTITY,
            Self::Bearing | Self::Clockwork { .. } | Self::Elevator { .. } => CONTRAPTION_ENTITY,
        }
    }
}

/// `ElevatorContraption.capture` as it goes: the cabin's contacts.
#[derive(Default)]
struct Cabin {
    contacts: usize,
    column: Option<super::elevator::ColumnCoords>,
    contact_y_offset: i32,
}

impl Cabin {
    /// One gathered block: a redstone contact looking sideways is the
    /// cabin's, and names the column of floor contacts it faces.
    fn capture(
        &mut self,
        kind: ContraptionKind,
        block: &Block,
        state: BlockStateId,
        local: BlockPos,
    ) {
        if matches!(kind, ContraptionKind::Elevator { .. })
            && block.name == super::elevator::REDSTONE_CONTACT
            && let Some(towards) = facing_of(state)
            && towards.is_horizontal()
        {
            self.contacts += 1;
            // `toLocalPos(pos.relative(facing))`: the column is the place
            // in front of the contact, its contacts facing it.
            let front = local.offset(towards.to_offset());
            self.column = Some(super::elevator::ColumnCoords {
                x: front.0.x,
                z: front.0.z,
                side: towards.opposite(),
            });
            self.contact_y_offset = front.0.y;
        }
    }

    /// `ElevatorContraption.assemble`: the cabin has exactly one contact,
    /// on a column no other elevator runs on. Any other contraption passes.
    fn checked(
        self,
        kind: ContraptionKind,
        world: &Arc<World>,
        anchor: &BlockPos,
    ) -> Result<ContraptionKind, String> {
        let ContraptionKind::Elevator { initial_offset, .. } = kind else {
            return Ok(kind);
        };
        let Some(column) = self.column else {
            return Err(super::elevator::NO_CONTACTS.to_owned());
        };
        if self.contacts > 1 {
            return Err(super::elevator::TOO_MANY_CONTACTS.to_owned());
        }
        if super::elevator::column_active(world, column.relative(anchor)) {
            return Err(super::elevator::COLUMN_CONFLICT.to_owned());
        }
        Ok(ContraptionKind::Elevator {
            initial_offset,
            column,
            contact_y_offset: self.contact_y_offset,
            max_contact_y: 0,
            min_contact_y: 0,
        })
    }
}

struct ContraptionData {
    controller_pos: BlockPos,
    anchor: BlockPos,
    facing: BlockDirection,
    rotation_axis: Axis,
    angle: f32,
    prev_angle: f32,
    angle_delta: f32,
    stalled: bool,
    disassembled: bool,
    /// `ElevatorContraption.arrived`.
    arrived: bool,
    kind: ContraptionKind,
    blocks: Vec<ContraptionBlock>,
    actors: Vec<ActorState>,
    storages: Vec<Arc<MountedInventory>>,
    seats: Vec<BlockPos>,
    glue: Vec<[f64; 6]>,
    bounds: [f32; 6],
    sail_blocks: i32,
}

/// Create's `ControlledContraptionEntity` for a bearing.
pub struct ControlledContraptionEntity {
    entity: Entity,
    data: Mutex<ContraptionData>,
    collider: Mutex<ColliderState>,
    /// Itself shared, for handing the entity to its controller.
    shared: Weak<Self>,
}

/// What `ContraptionCollider` sees of the contraption in a tick.
pub(super) struct ColliderFrame {
    /// `position()`, which is `getAnchorVec()` for a controlled contraption.
    pub anchor: Vector3<f64>,
    /// `getPrevPositionVec()` as the collider keeps it: where it stood at the last pass.
    pub prev_anchor: Option<Vector3<f64>>,
    pub axis: Axis,
    pub angle: f32,
    pub prev_angle: f32,
    /// A `TranslatingContraption`, an elevator's cabin: it travels and never turns.
    pub translating: bool,
    /// `contraption.bounds`: the envelope of its blocks, about the anchor.
    pub bounds: [f32; 6],
    /// Its blocks by where they are about the anchor.
    pub blocks: FxHashMap<BlockPos, BlockStateId>,
}

impl ColliderFrame {
    /// `contraption.bounds` moved to where the contraption stands.
    pub fn world_bounds(&self) -> BoundingBox {
        let [min_x, min_y, min_z, max_x, max_y, max_z] = self.bounds;
        BoundingBox::new(
            self.anchor.add(&Vector3::new(
                f64::from(min_x),
                f64::from(min_y),
                f64::from(min_z),
            )),
            self.anchor.add(&Vector3::new(
                f64::from(max_x),
                f64::from(max_y),
                f64::from(max_z),
            )),
        )
    }

    /// `toLocalVector(world, 0)`.
    pub fn to_local(&self, world: Vector3<f64>) -> Vector3<f64> {
        self.to_local_at(world, f64::from(self.angle), self.anchor)
    }

    /// `toLocalVector` for a turn by `angle`, as it stood about `anchor`.
    pub fn to_local_at(
        &self,
        world: Vector3<f64>,
        angle: f64,
        anchor: Vector3<f64>,
    ) -> Vector3<f64> {
        let half = Vector3::new(0.5, 0.5, 0.5);
        rotate_vec(world.sub(&anchor).sub(&half), -angle, self.axis).add(&half)
    }

    /// `toGlobalVector` for a turn by `angle`, about `anchor`.
    pub fn to_global_at(
        &self,
        local: Vector3<f64>,
        angle: f64,
        anchor: Vector3<f64>,
    ) -> Vector3<f64> {
        let half = Vector3::new(0.5, 0.5, 0.5);
        rotate_vec(local.sub(&half), angle, self.axis)
            .add(&half)
            .add(&anchor)
    }
}

/// `AbstractContraptionEntity.tick`: an entity is off `collidingEntities`
/// this many ticks after it last stood on the contraption.
const COLLIDING_ENTITY_LIFETIME: u32 = 3;

/// What the collider remembers of the contraption between ticks.
#[derive(Default)]
struct ColliderState {
    prev_anchor: Option<Vector3<f64>>,
    /// `collidingEntities`: the entities standing on it, by id, and the
    /// ticks since each last did.
    colliding: FxHashMap<i32, u32>,
}

impl ControlledContraptionEntity {
    /// Gathers the blocks and glue from `world`, removes them cleanly, and
    /// spawns a `create:stationary_contraption` entity at `anchor`.
    pub fn assemble(
        world: &Arc<World>,
        controller_pos: BlockPos,
        anchor: BlockPos,
        facing: BlockDirection,
        gathered: &Gathered,
        min_sails: i32,
    ) -> Result<Option<Arc<Self>>, String> {
        Self::assemble_kind(
            world,
            controller_pos,
            anchor,
            facing,
            gathered,
            min_sails,
            ContraptionKind::Bearing,
        )
    }

    /// The same, for a contraption of `kind`: a clockwork bearing's hand
    /// differs in what its NBT says of itself, Aeronautics' propeller
    /// bearing's is an entity of its own, and an elevator's cabin is found
    /// its contact by (`ElevatorContraption.assemble`).
    #[expect(clippy::too_many_lines)]
    pub(super) fn assemble_kind(
        world: &Arc<World>,
        controller_pos: BlockPos,
        anchor: BlockPos,
        facing: BlockDirection,
        gathered: &Gathered,
        min_sails: i32,
        mut kind: ContraptionKind,
    ) -> Result<Option<Arc<Self>>, String> {
        let Some(entity_type) = EntityType::from_name(kind.entity_type()) else {
            return Ok(None);
        };
        let axis = facing.to_axis();

        let mut blocks = Vec::with_capacity(gathered.blocks.len());
        let mut actors = Vec::new();
        let mut storages = Vec::new();
        let mut sail_blocks = 0;
        let mut seen = FxHashSet::default();
        let mut cabin = Cabin::default();
        for &world_pos in &gathered.blocks {
            let pos = BlockPos(world_pos);
            let local = BlockPos(world_pos - anchor.0);
            if !seen.insert(local) {
                continue;
            }
            let (block, state) = world.get_block_and_state(&pos);
            if mods::block_has_tag(block, "create:windmill_sails") {
                sail_blocks += 1;
            }
            cabin.capture(kind, block, state.id, local);
            let (nbt, update_tag) = world.get_block_entity(&pos).map_or((None, None), |be| {
                if is_mountable_storage(block)
                    && let Some(inv) = Arc::clone(&be).get_inventory()
                    && let Some(mounted) =
                        MountedInventory::from_inventory(local, block, inv.as_ref())
                {
                    storages.push(Arc::new(mounted));
                }
                let mut full = NbtCompound::new();
                be.write_internal(&mut full);
                full.child_tags
                    .retain(|k, _| !matches!(&**k, "x" | "y" | "z"));
                let update = be.chunk_data_nbt();
                (Some(full), update)
            });
            if let Some(kind) = ActorKind::from_block(block) {
                actors.push(ActorState::new(local, state.id, kind));
            }
            blocks.push(ContraptionBlock {
                local_pos: local,
                state_id: state.id,
                nbt,
                update_tag,
            });
        }
        if blocks.is_empty() {
            return Ok(None);
        }
        if sail_blocks < min_sails {
            return Err(format!(
                "not enough windmill sails ({sail_blocks}/{min_sails})"
            ));
        }
        kind = cabin.checked(kind, world, &anchor)?;

        let seats: Vec<BlockPos> = gathered
            .seats
            .iter()
            .map(|&pos| BlockPos(pos - anchor.0))
            .collect();

        let glue = take_super_glue(world, &gathered.glue, anchor);
        remove_blocks_from_world(world, &blocks, anchor);

        let bounds = if matches!(kind, ContraptionKind::Elevator { .. }) {
            tight_bounds(&blocks)
        } else {
            expand_bounds_around_axis(&blocks, axis)
        };
        let pos = anchor.0.to_f64();
        let entity = Entity::new(Arc::clone(world), pos, entity_type);
        entity
            .no_physics
            .store(true, std::sync::atomic::Ordering::Relaxed);
        entity
            .invulnerable
            .store(true, std::sync::atomic::Ordering::Relaxed);

        let contraption = Arc::new_cyclic(|shared| Self {
            entity,
            data: Mutex::new(ContraptionData {
                controller_pos,
                anchor,
                facing,
                rotation_axis: axis,
                angle: 0.0,
                prev_angle: 0.0,
                angle_delta: 0.0,
                stalled: false,
                disassembled: false,
                arrived: false,
                kind,
                blocks,
                actors,
                storages,
                seats,
                glue,
                bounds,
                sail_blocks,
            }),
            collider: Mutex::new(ColliderState::default()),
            shared: shared.clone(),
        });
        world.spawn_entity(contraption.clone());
        Ok(Some(contraption))
    }

    /// What `ContraptionCollider` sees this tick; `None` once the contraption
    /// is disassembled.
    pub(super) fn collider_frame(&self) -> Option<ColliderFrame> {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if data.disassembled {
            return None;
        }
        let mut collider = self
            .collider
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // `tick()`: entities are off `collidingEntities` three ticks after they last stood on it.
        collider.colliding.retain(|_, ticks| {
            *ticks += 1;
            *ticks <= COLLIDING_ENTITY_LIFETIME
        });
        let anchor = self.entity.pos.load();
        let prev_anchor = collider.prev_anchor.replace(anchor);
        Some(ColliderFrame {
            anchor,
            prev_anchor,
            axis: data.rotation_axis,
            angle: data.angle,
            prev_angle: data.prev_angle,
            translating: matches!(data.kind, ContraptionKind::Elevator { .. }),
            bounds: data.bounds,
            blocks: data
                .blocks
                .iter()
                .map(|block| (block.local_pos, block.state_id))
                .collect(),
        })
    }

    /// `registerColliding`.
    pub(super) fn register_colliding(&self, entity_id: i32) {
        self.collider
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .colliding
            .insert(entity_id, 0);
    }

    /// `ElevatorContraption`'s own data, for the pulley that hangs this
    /// contraption; `None` for any other kind.
    #[must_use]
    pub fn elevator(&self) -> Option<super::elevator::ElevatorData> {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match data.kind {
            ContraptionKind::Elevator {
                initial_offset,
                column,
                contact_y_offset,
                max_contact_y,
                min_contact_y,
            } => Some(super::elevator::ElevatorData {
                anchor: data.anchor,
                initial_offset,
                column: column.relative(&data.anchor),
                contact_y_offset,
                max_contact_y,
                min_contact_y,
                arrived: data.arrived,
            }),
            _ => None,
        }
    }

    /// `ElevatorPulleyBlockEntity.assemble`'s last step on the contraption:
    /// the contacts it may reach.
    pub fn set_elevator_reach(&self, highest: i32, lowest: i32) {
        let mut data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let ContraptionKind::Elevator {
            max_contact_y,
            min_contact_y,
            ..
        } = &mut data.kind
        {
            *max_contact_y = highest;
            *min_contact_y = lowest;
        }
    }

    /// `ElevatorContraption.arrived`.
    pub fn set_arrived(&self, arrived: bool) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .arrived = arrived;
    }

    /// Where the entity stands, as a translating contraption's blocks hang
    /// from.
    #[must_use]
    pub fn position(&self) -> Vector3<f64> {
        self.entity.pos.load()
    }

    /// `AbstractContraptionEntity.setPos`, for a contraption that travels.
    pub fn set_position(&self, position: Vector3<f64>) {
        self.entity.set_pos(position);
    }

    /// `AbstractContraptionEntity.setContraptionMotion`.
    pub fn set_contraption_motion(&self, motion: Vector3<f64>) {
        self.entity.velocity.store(motion);
    }

    /// Number of `create:windmill_sails` blocks on this contraption.
    #[must_use]
    pub fn sail_blocks(&self) -> i32 {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sail_blocks
    }

    /// `PropellerBearingBlockEntity.findSails`: the rings of sails, as
    /// their offset along the way the bearing faces (`offset + 1`) and
    /// their outer radius: the furthest sail's distance from the axis, and
    /// half a block more.
    #[must_use]
    pub fn sail_layers(&self) -> Vec<(f64, f64)> {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let axis = data.rotation_axis;
        let mut rings: Vec<(i32, i32)> = Vec::new();
        for block in &data.blocks {
            if !mods::block_has_tag(
                Block::from_state_id(block.state_id),
                "create:windmill_sails",
            ) {
                continue;
            }
            let (offset, radius) = split_along(&block.local_pos.0, axis);
            match rings.iter_mut().find(|(ring, _)| *ring == offset) {
                Some((_, furthest)) => *furthest = (*furthest).max(radius),
                None => rings.push((offset, radius)),
            }
        }
        rings
            .into_iter()
            .map(|(offset, radius)| (f64::from(offset + 1), f64::from(radius).sqrt() + 0.5))
            .collect()
    }

    /// `BearingSlowdownController.getSymmetry` as an angle: 90 when the
    /// contraption looks the same every quarter turn about its axis, 180
    /// every half, else 360.
    #[must_use]
    pub fn symmetry_angle(&self) -> f32 {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let axis = data.rotation_axis;
        let state_at = |at: &Vector3<i32>| {
            data.blocks
                .iter()
                .find(|block| &block.local_pos.0 == at)
                .map(|block| block.state_id)
        };
        let mut quarter = true;
        let mut half = true;
        for block in &data.blocks {
            let once = quarter_turn(&block.local_pos.0, axis);
            let twice = quarter_turn(&once, axis);
            if state_at(&once) != Some(block.state_id) {
                quarter = false;
            }
            if state_at(&twice) != Some(block.state_id) {
                half = false;
            }
        }
        if quarter {
            90.0
        } else if half {
            180.0
        } else {
            360.0
        }
    }

    /// Entity id.
    #[must_use]
    pub const fn id(&self) -> i32 {
        self.entity.entity_id
    }

    /// Whether any actor currently holds this contraption stalled.
    #[must_use]
    pub fn is_stalled(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stalled
    }

    /// Current rotation angle in degrees.
    #[must_use]
    pub fn angle(&self) -> f32 {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .angle
    }

    /// `ControlledContraptionEntity.setAngle`.
    pub fn set_angle(&self, angle: f32) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .angle = angle;
    }

    /// `ControlledContraptionEntity.setRotationAxis`.
    pub fn set_rotation_axis(&self, axis: Axis) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rotation_axis = axis;
    }

    /// `Contraption.stop`: cancels any in-flight actor breaking animations and
    /// resets actor motion.
    pub fn stop(&self, world: &Arc<World>) {
        let mut data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cancel_all_actors(world, &mut data.actors);
        data.stalled = false;
    }

    /// `AbstractContraptionEntity.disassemble`: snaps the contraption to the
    /// nearest quarter turn, places all blocks and glue back into `world`,
    /// notifies tracking clients, and removes the entity immediately.
    pub fn disassemble(&self, world: &Arc<World>) {
        let (transform, blocks, storages, glue, axis, angle) = {
            let mut data = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if data.disassembled {
                return;
            }
            data.disassembled = true;
            cancel_all_actors(world, &mut data.actors);
            data.stalled = false;
            // An elevator's cabin goes back where it hangs, unturned.
            let transform = match data.kind {
                ContraptionKind::Elevator { .. } => StructureTransform {
                    offset: BlockPos(self.entity.pos.load().floor_to_i32()),
                    angle: 0,
                    axis: Axis::Y,
                    rotation: Rotation::None,
                },
                _ => StructureTransform::from_angle(data.anchor, data.rotation_axis, data.angle),
            };
            let blocks = std::mem::take(&mut data.blocks);
            let storages = std::mem::take(&mut data.storages);
            let glue = std::mem::take(&mut data.glue);
            (
                transform,
                blocks,
                storages,
                glue,
                data.rotation_axis,
                data.angle,
            )
        };

        self.send_disassembly_packet(world, transform);
        place_blocks_into_world(world, &blocks, &storages, transform);
        restore_glue(world, &glue, transform);
        self.move_collided_entities_on_disassembly(world, transform, axis, angle);
        world.remove_entity(self);
    }

    /// `AbstractContraptionEntity.moveCollidedEntitiesOnDisassembly`: those
    /// standing on the contraption land where their spot is put back.
    fn move_collided_entities_on_disassembly(
        &self,
        world: &Arc<World>,
        transform: StructureTransform,
        axis: Axis,
        angle: f32,
    ) {
        let ids: Vec<i32> = self
            .collider
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .colliding
            .keys()
            .copied()
            .collect();
        let anchor = self.entity.pos.load();
        let half = Vector3::new(0.5, 0.5, 0.5);
        for id in ids {
            let Some(entity) = world.get_entity_by_id(id) else {
                continue;
            };
            let position = entity.get_entity().pos.load();
            let local =
                rotate_vec(position.sub(&anchor).sub(&half), -f64::from(angle), axis).add(&half);
            let moved = transform.apply_vec(local);
            entity
                .get_entity()
                .set_pos(Vector3::new(moved.x, moved.y + 0.0625, moved.z));
        }
    }

    fn send_disassembly_packet(&self, world: &World, transform: StructureTransform) {
        let mut buf = Vec::with_capacity(32);
        if buf.write_i32(self.entity.entity_id).is_err() || !transform.encode(&mut buf) {
            return;
        }
        let packet = CCustomPayload::new(CONTRAPTION_DISASSEMBLE, &buf);
        if let Some(tracked) = world
            .entity_tracker
            .get_tracked_entity(self.entity.entity_id)
        {
            tracked.send_to_tracking_players(&packet, world);
        }
    }

    fn send_stall_packet(&self, world: &World, angle: f32) {
        let pos = self.entity.pos.load();
        let mut buf = Vec::with_capacity(32);
        if buf.write_i32(self.entity.entity_id).is_err()
            || buf.write_f64(pos.x).is_err()
            || buf.write_f64(pos.y).is_err()
            || buf.write_f64(pos.z).is_err()
            || buf.write_f32(angle).is_err()
        {
            return;
        }
        let packet = CCustomPayload::new(CONTRAPTION_STALL, &buf);
        if let Some(tracked) = world
            .entity_tracker
            .get_tracked_entity(self.entity.entity_id)
        {
            tracked.send_to_tracking_players(&packet, world);
        }
    }

    /// `AbstractContraptionEntity.tickActors` + `ControlledContraptionEntity.shouldActorTrigger`.
    fn tick_actors(&self, world: &Arc<World>) {
        let (stalled_before, stalled_now, angle, controller_pos) = {
            let mut data = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if data.disassembled {
                return;
            }
            data.angle_delta = data.angle - data.prev_angle;
            data.prev_angle = data.angle;
            let stalled_before = data.stalled;
            let anchor = data.anchor;
            let angle = data.angle;
            let angle_delta = data.angle_delta;
            let axis = data.rotation_axis;
            let facing = data.facing;
            let storages = data.storages.clone();

            let mut any_stalled = false;
            for actor in &mut data.actors {
                tick_one_actor(
                    world,
                    actor,
                    &storages,
                    anchor,
                    angle,
                    angle_delta,
                    axis,
                    facing,
                );
                any_stalled |= actor.stall;
            }
            data.stalled = any_stalled;
            (stalled_before, any_stalled, angle, data.controller_pos)
        };

        if !stalled_before && stalled_now {
            self.send_stall_packet(world, angle);
            if let Some(be) = world.get_block_entity(&controller_pos) {
                let any = be.as_any();
                if let Some(bearing) =
                    any.downcast_ref::<super::bearing::MechanicalBearingBlockEntity>()
                {
                    bearing.on_stall(world);
                } else if let Some(pulley) =
                    any.downcast_ref::<super::elevator::ElevatorPulleyBlockEntity>()
                {
                    pulley.on_stall(world);
                }
            }
        }
        if stalled_now != stalled_before {
            self.entity
                .send_meta_data(&[Metadata::new(DATA_STALLED, stalled_now)], None);
        }
    }

    /// The spawn NBT read by `ControlledContraptionEntity.readSpawnData`.
    fn build_spawn_nbt(&self) -> NbtCompound {
        let mut root = NbtCompound::new();
        self.write_additional(&mut root, true);
        root
    }

    /// `ControlledContraptionEntity.writeAdditional` over
    /// `AbstractContraptionEntity.writeAdditional` and `Contraption.writeNBT`.
    /// `spawn` is a spawn packet, which carries update tags and no contents;
    /// what is saved keeps every block entity's NBT, the super glue and what
    /// the mounted storages hold.
    fn write_additional(&self, root: &mut NbtCompound, spawn: bool) {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // `ControllerRelative` counts from wherever the entity stands.
        let at = self.entity.pos.load().floor_to_i32();
        let rel = data.controller_pos.0 - at;
        root.put(
            "ControllerRelative",
            NbtTag::IntArray(vec![rel.x, rel.y, rel.z]),
        );
        // `writeAdditional` names the axis of one that turns only.
        if !matches!(data.kind, ContraptionKind::Elevator { .. }) {
            root.put_string("Axis", axis_enum_name(data.rotation_axis).to_owned());
        }
        root.put_float("Angle", data.angle);
        root.put_bool("Stalled", data.stalled);
        root.put_bool("Initialized", true);

        let mut contraption = NbtCompound::new();
        contraption.put_string("Type", data.kind.type_name().to_owned());
        if let ContraptionKind::Elevator {
            initial_offset,
            column,
            contact_y_offset,
            max_contact_y,
            min_contact_y,
        } = data.kind
        {
            // `PulleyContraption.writeNBT`, then `ElevatorContraption.writeNBT`.
            contraption.put_int("InitialOffset", initial_offset);
            contraption.put_bool("Arrived", data.arrived);
            let mut coords = NbtCompound::new();
            coords.put_int("X", column.x);
            coords.put_int("Z", column.z);
            coords.put_string("Side", super::elevator::enum_name(column.side).to_owned());
            contraption.put_compound("Column", coords);
            contraption.put_int("ContactY", contact_y_offset);
            contraption.put_int("MaxContactY", max_contact_y);
            contraption.put_int("MinContactY", min_contact_y);
        } else if let ContraptionKind::Clockwork { hand, offset } = data.kind {
            // `ClockworkContraption.writeNBT` extends `Contraption` directly (not `BearingContraption`).
            contraption.put_int("facing", super::direction_3d(data.facing));
            contraption.put_int("offset", offset);
            contraption.put_string("HandType", hand.name().to_owned());
        } else {
            // `BearingContraption.writeNBT`.
            contraption.put_int("Sails", data.sail_blocks);
            contraption.put_int("Facing", i32::from(data.facing.to_index()));
        }
        contraption.put(
            "Anchor",
            NbtTag::IntArray(vec![data.anchor.0.x, data.anchor.0.y, data.anchor.0.z]),
        );
        contraption.put_bool("Stalled", data.stalled);
        contraption.put_bool("BottomlessSupply", false);
        contraption.put(
            "BoundsFront",
            NbtTag::List(data.bounds.iter().map(|&v| NbtTag::Float(v)).collect()),
        );
        contraption.put_compound("Blocks", write_blocks_compound(&data.blocks, spawn));
        contraption.put("Actors", write_actors_list(&data.actors));
        write_kept(&mut contraption, &data, spawn);
        root.put_compound("Contraption", contraption);
    }

    /// `ControlledContraptionEntity.readAdditional` over
    /// `Contraption.readNBT`: the contraption as `write_additional` saved it.
    /// `false` without one to read.
    fn read_additional(&self, root: &NbtCompound) -> bool {
        self.try_read_additional(root).is_some()
    }

    /// `read_additional`'s work, `None` where there is nothing to read.
    fn try_read_additional(&self, root: &NbtCompound) -> Option<()> {
        let saved = root.get_compound("Contraption")?;
        // `ControllerRelative` counts from wherever the entity stands.
        let at = self.entity.pos.load().floor_to_i32();
        let controller_pos =
            nbt_block_pos(root, "ControllerRelative").map(|rel| BlockPos(at + rel.0));
        let anchor = nbt_block_pos(saved, "Anchor");
        let propeller =
            self.entity.entity_type.resource_name == super::propeller::PROPELLER_CONTRAPTION_ENTITY;
        let (kind, facing) = read_kind(saved, propeller)?;
        let blocks = saved
            .get_compound("Blocks")
            .and_then(read_blocks_compound)
            .filter(|blocks| !blocks.is_empty());
        let blocks = blocks?;
        let Kept {
            storages,
            seats,
            glue,
        } = read_kept(saved, &blocks);
        let (controller_pos, anchor) = (
            controller_pos.unwrap_or_else(|| anchor.unwrap_or(BlockPos(at))),
            anchor?,
        );
        let saved_actors = read_actors_map(saved);
        let mut actors = Vec::new();
        let mut counted_sails = 0;
        for entry in &blocks {
            let block = Block::from_state_id(entry.state_id);
            if mods::block_has_tag(block, "create:windmill_sails") {
                counted_sails += 1;
            }
            if let Some(kind) = ActorKind::from_block(block) {
                let mut actor = ActorState::new(entry.local_pos, entry.state_id, kind);
                if let Some(actor_nbt) = saved_actors.get(&entry.local_pos) {
                    apply_actor_nbt(&mut actor, actor_nbt);
                }
                actors.push(actor);
            }
        }
        let sail_blocks = saved.get_int("Sails").unwrap_or(counted_sails);
        let rotation_axis =
            root.get_string("Axis")
                .and_then(axis_from_name)
                .unwrap_or(match kind {
                    ContraptionKind::Elevator { .. } => Axis::Y,
                    _ => facing.to_axis(),
                });
        let bounds = saved
            .get_list("BoundsFront")
            .filter(|list| list.len() >= 6)
            .map_or_else(
                || {
                    if matches!(kind, ContraptionKind::Elevator { .. }) {
                        tight_bounds(&blocks)
                    } else {
                        expand_bounds_around_axis(&blocks, rotation_axis)
                    }
                },
                |list| {
                    let mut bounds = [0.0; 6];
                    for (slot, tag) in bounds.iter_mut().zip(list) {
                        *slot = tag.extract_float().unwrap_or(0.0);
                    }
                    bounds
                },
            );
        let angle = root.get_float("Angle").unwrap_or(0.0);
        let stalled = root
            .get_bool("Stalled")
            .or_else(|| saved.get_bool("Stalled"))
            .unwrap_or(false);
        let arrived = saved.get_bool("Arrived").unwrap_or(false);
        if stalled {
            self.entity.synched_data.set(DATA_STALLED, true);
        }
        *self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ContraptionData {
            controller_pos,
            anchor,
            facing,
            rotation_axis,
            angle,
            prev_angle: angle,
            angle_delta: 0.0,
            stalled,
            disassembled: false,
            arrived,
            kind,
            blocks,
            actors,
            storages,
            seats,
            glue,
            bounds,
            sail_blocks,
        };
        Some(())
    }

    /// The entity a saved contraption is read into (`EntityType.create`):
    /// nothing in it until `read_nbt_non_mut`.
    pub(crate) fn from_entity(entity: Entity) -> Arc<Self> {
        entity
            .no_physics
            .store(true, std::sync::atomic::Ordering::Relaxed);
        entity
            .invulnerable
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Arc::new_cyclic(|shared| Self {
            entity,
            data: Mutex::new(ContraptionData {
                controller_pos: BlockPos(Vector3::new(0, 0, 0)),
                anchor: BlockPos(Vector3::new(0, 0, 0)),
                facing: BlockDirection::Up,
                rotation_axis: Axis::Y,
                angle: 0.0,
                prev_angle: 0.0,
                angle_delta: 0.0,
                stalled: false,
                disassembled: false,
                arrived: false,
                kind: ContraptionKind::Bearing,
                blocks: Vec::new(),
                actors: Vec::new(),
                storages: Vec::new(),
                seats: Vec::new(),
                glue: Vec::new(),
                bounds: [0.0; 6],
                sail_blocks: 0,
            }),
            collider: Mutex::new(ColliderState::default()),
            shared: shared.clone(),
        })
    }

    /// Whether the contraption carries any block: a saved entity without its
    /// contraption has nothing to show or place.
    #[must_use]
    pub(super) fn is_empty(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .blocks
            .is_empty()
    }

    /// What kind of bearing's contraption this is.
    pub(super) fn kind(&self) -> ContraptionKind {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .kind
    }
}

/// `NBTHelper.readBlockPos`: an int array, or vanilla's `X`, `Y`, `Z`.
fn nbt_block_pos(nbt: &NbtCompound, key: &str) -> Option<BlockPos> {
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

/// `NBTHelper.readEnum(compound, "Axis", Axis.class)`.
fn axis_from_name(name: &str) -> Option<Axis> {
    match name {
        "X" => Some(Axis::X),
        "Y" => Some(Axis::Y),
        "Z" => Some(Axis::Z),
        _ => None,
    }
}

/// `Contraption.writeNBT`'s glue boxes and seats, and
/// `MountedStorageManager.write`: a spawn packet only names the storages, a
/// saved contraption keeps their stacks.
fn write_kept(contraption: &mut NbtCompound, data: &ContraptionData, spawn: bool) {
    // `Contraption.writeNBT`: glue boxes are saved to disk only, as
    // `SuperGlueEntity.writeBoundingBox` (`From` / `To` double lists).
    if !spawn {
        contraption.put(
            "Superglue",
            NbtTag::List(
                data.glue
                    .iter()
                    .map(|b| {
                        let mut c = NbtCompound::new();
                        c.put("From", vec3_nbt(Vector3::new(b[0], b[1], b[2])));
                        c.put("To", vec3_nbt(Vector3::new(b[3], b[4], b[5])));
                        NbtTag::Compound(c)
                    })
                    .collect(),
            ),
        );
    }
    contraption.put(
        "Seats",
        NbtTag::List(
            data.seats
                .iter()
                .map(|pos| {
                    let mut c = NbtCompound::new();
                    c.put("Pos", NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]));
                    NbtTag::Compound(c)
                })
                .collect(),
        ),
    );
    contraption.put("Passengers", NbtTag::List(Vec::new()));
    contraption.put("SubContraptions", NbtTag::List(Vec::new()));
    contraption.put("CapturedMultiblocks", NbtTag::List(Vec::new()));
    contraption.put("DisabledActors", NbtTag::List(Vec::new()));
    contraption.put("Interactors", NbtTag::List(Vec::new()));
    if !spawn && !data.storages.is_empty() {
        let items: Vec<NbtTag> = data
            .storages
            .iter()
            .map(|storage| {
                let mut entry = NbtCompound::new();
                entry.put(
                    "pos",
                    NbtTag::IntArray(vec![
                        storage.local_pos.0.x,
                        storage.local_pos.0.y,
                        storage.local_pos.0.z,
                    ]),
                );
                // `MountedItemStorage.CODEC`: the storage's type, and the
                // handler it wraps (`ItemSlots.CODEC`).
                let block = data
                    .blocks
                    .iter()
                    .find(|held| held.local_pos == storage.local_pos)
                    .map(|held| Block::from_state_id(held.state_id));
                let mut saved = NbtCompound::new();
                saved.put_string(
                    "type",
                    block
                        .map_or("create:fallback", mounted_storage_type)
                        .to_owned(),
                );
                let mut value = NbtCompound::new();
                storage.write(&mut value);
                saved.put_compound("value", value);
                entry.put_compound("storage", saved);
                NbtTag::Compound(entry)
            })
            .collect();
        contraption.put("items", NbtTag::List(items));
    }
    if spawn {
        contraption.put(
            "interactable_positions",
            NbtTag::List(
                data.storages
                    .iter()
                    .map(|storage| {
                        let mut c = NbtCompound::new();
                        c.put_int("X", storage.local_pos.0.x);
                        c.put_int("Y", storage.local_pos.0.y);
                        c.put_int("Z", storage.local_pos.0.z);
                        NbtTag::Compound(c)
                    })
                    .collect(),
            ),
        );
    }
}

/// `Contraption.readNBT`'s `Type` with what the kind says of itself, and the
/// `Facing` a bearing's contraption turns about; `propeller` is whether the
/// entity is Aeronautics' own, which carries a `create:bearing` too.
fn read_kind(saved: &NbtCompound, propeller: bool) -> Option<(ContraptionKind, BlockDirection)> {
    match saved.get_string("Type") {
        Some("create:bearing") => Some((
            if propeller {
                ContraptionKind::PropellerBearing
            } else {
                ContraptionKind::Bearing
            },
            saved
                .get_int("Facing")
                .and_then(|v| u8::try_from(v).ok())
                .and_then(BlockDirection::from_index)
                .unwrap_or(BlockDirection::Down),
        )),
        Some("create:clockwork") => Some((
            ContraptionKind::Clockwork {
                hand: match saved.get_string("HandType") {
                    Some("MINUTE") => ClockHand::Minute,
                    _ => ClockHand::Hour,
                },
                offset: saved.get_int("offset").unwrap_or(0),
            },
            saved
                .get_int("facing")
                .and_then(super::direction_from_3d)
                .unwrap_or(BlockDirection::Down),
        )),
        Some("create:elevator") => {
            let column = saved.get_compound("Column")?;
            Some((
                ContraptionKind::Elevator {
                    initial_offset: saved.get_int("InitialOffset").unwrap_or(0),
                    column: super::elevator::ColumnCoords {
                        x: column.get_int("X").unwrap_or(0),
                        z: column.get_int("Z").unwrap_or(0),
                        side: super::elevator::direction_enum(column.get_string("Side")?)?,
                    },
                    contact_y_offset: saved.get_int("ContactY").unwrap_or(0),
                    max_contact_y: saved.get_int("MaxContactY").unwrap_or(0),
                    min_contact_y: saved.get_int("MinContactY").unwrap_or(0),
                },
                BlockDirection::Down,
            ))
        }
        _ => None,
    }
}

/// The super glue boxes, the seats and the mounted storages' stacks, as
/// `write_kept` kept them; a storage needs its block among `blocks` for
/// what it is called.
struct Kept {
    storages: Vec<Arc<MountedInventory>>,
    seats: Vec<BlockPos>,
    glue: Vec<[f64; 6]>,
}

fn read_kept(saved: &NbtCompound, blocks: &[ContraptionBlock]) -> Kept {
    let storages = saved
        .get_list("items")
        .map(|entries| {
            entries
                .iter()
                .filter_map(|tag| {
                    let NbtTag::Compound(entry) = tag else {
                        return None;
                    };
                    let pos = nbt_block_pos(entry, "pos")?;
                    let block = Block::from_state_id(
                        blocks.iter().find(|held| held.local_pos == pos)?.state_id,
                    );
                    MountedInventory::read(
                        pos,
                        block,
                        entry.get_compound("storage")?.get_compound("value")?,
                    )
                    .map(Arc::new)
                })
                .collect()
        })
        .unwrap_or_default();
    let seats = saved
        .get_list("Seats")
        .map(|list| {
            list.iter()
                .filter_map(|tag| {
                    let NbtTag::Compound(seat) = tag else {
                        return None;
                    };
                    nbt_block_pos(seat, "Pos")
                })
                .collect()
        })
        .unwrap_or_default();
    let glue = saved
        .get_list("Superglue")
        .map(|list| {
            list.iter()
                .filter_map(|tag| {
                    let NbtTag::Compound(c) = tag else {
                        return None;
                    };
                    if let (Some(from), Some(to)) =
                        (read_vec3_nbt(c, "From"), read_vec3_nbt(c, "To"))
                    {
                        return Some([
                            from.x.min(to.x),
                            from.y.min(to.y),
                            from.z.min(to.z),
                            from.x.max(to.x),
                            from.y.max(to.y),
                            from.z.max(to.z),
                        ]);
                    }
                    // Legacy Pumpkin saves wrote flat Min/Max doubles.
                    Some([
                        c.get_double("MinX")?,
                        c.get_double("MinY")?,
                        c.get_double("MinZ")?,
                        c.get_double("MaxX")?,
                        c.get_double("MaxY")?,
                        c.get_double("MaxZ")?,
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    Kept {
        storages,
        seats,
        glue,
    }
}

impl EntityBase for ControlledContraptionEntity {
    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    /// `ControlledContraptionEntity.tickContraption`.
    fn tick(&self, _caller: &dyn EntityBase, _server: &Server) {
        let world = self.entity.world.load_full();
        let (controller_pos, disassembled) = {
            let data = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (data.controller_pos, data.disassembled)
        };
        if disassembled {
            return;
        }
        // An entity saved without its contraption has nothing to carry:
        // vanilla discards one without its contraption.
        if self.is_empty() {
            world.remove_entity(self);
            return;
        }
        self.tick_actors(&world);
        if !world
            .level
            .is_chunk_loaded(&controller_pos.chunk_position())
        {
            return;
        }
        match world.get_block_entity(&controller_pos) {
            // The controller takes back a contraption it does not hold yet:
            // one loaded with its chunk.
            Some(controller) if super::is_controller(controller.as_ref()) => {
                if !super::holds_contraption(controller.as_ref(), self)
                    && let Some(shared) = self.shared.upgrade()
                {
                    super::attach_contraption(&world, controller.as_ref(), &shared);
                }
            }
            // Gone, the bearing that owned us: the blocks go back rather
            // than vanilla's `discard`, which loses them.
            _ => {
                self.disassemble(&world);
            }
        }
    }

    /// `addAdditionalSaveData`: the contraption, with all it carries.
    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        self.write_additional(nbt, false);
    }

    /// `readAdditionalSaveData`.
    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.read_additional(nbt);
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

    fn interact(
        &self,
        _player: &Arc<Player>,
        _item_stack: &mut pumpkin_data::item_stack::ItemStack,
    ) -> bool {
        false
    }

    fn neoforge_spawn_data(&self) -> Option<Vec<u8>> {
        let nbt = self.build_spawn_nbt();
        let mut payload = Vec::new();
        payload
            .write_compound_nbt_with_version(
                Some(&nbt),
                &pumpkin_util::version::JavaMinecraftVersion::V_1_21,
            )
            .ok()?;
        let mut out = Vec::with_capacity(payload.len() + 10);
        out.write_var_int(&VarInt(self.entity.entity_id)).ok()?;
        out.write_var_int(&VarInt(i32::try_from(payload.len()).ok()?))
            .ok()?;
        out.extend_from_slice(&payload);
        Some(out)
    }

    fn send_bedrock_spawn_packet(&self, _client: &BedrockClient) {}
}

/// `MountedStorageManager.handlePlayerStorageInteraction`: the inventory a
/// click on the block at `local_pos` opens, with its title; `None` when no
/// mounted storage is there. A double chest opens as one, its halves joined
/// the way `ChestMountedStorage.getHandlerForMenu` joins them.
fn storage_to_open(
    data: &ContraptionData,
    local_pos: BlockPos,
) -> Option<(Arc<dyn Inventory>, String, Sound)> {
    let storage = data.storages.iter().find(|s| s.local_pos == local_pos)?;
    let open_sound = storage.open_sound;
    let chest_half = data
        .blocks
        .iter()
        .find(|entry| entry.local_pos == local_pos)
        .and_then(|entry| ChestHalf::from_state(entry.state_id));
    let Some((half, facing)) = chest_half else {
        return Some((
            Arc::clone(storage) as Arc<dyn Inventory>,
            storage.title.clone(),
            open_sound,
        ));
    };
    let other_local = BlockPos(local_pos.0 + half.connected_towards(facing).to_offset());
    let clicked_block = data
        .blocks
        .iter()
        .find(|entry| entry.local_pos == local_pos)
        .map(|entry| Block::from_state_id(entry.state_id).id);
    // `getOtherHalf`: the other half is the same chest block, faces the same
    // way, and is the opposite type.
    let other_half = data.blocks.iter().any(|entry| {
        entry.local_pos == other_local
            && Some(Block::from_state_id(entry.state_id).id) == clicked_block
            && ChestHalf::from_state(entry.state_id).is_some_and(|(other, other_facing)| {
                other == half.opposite() && other_facing == facing
            })
    });
    let combined = other_half
        .then(|| {
            data.storages
                .iter()
                .find(|s| s.local_pos == other_local)
                .cloned()
        })
        .flatten()
        .and_then(|other| storage.with_other_half(other, half));
    let (inventory, title) = combined.map_or_else(
        || {
            (
                Arc::clone(storage) as Arc<dyn Inventory>,
                storage.title.clone(),
            )
        },
        |combined| (combined, "Large Chest".to_owned()),
    );
    Some((inventory, title, open_sound))
}

/// `ContraptionInteractionPacket.handle` (`create:contraption_interact`):
/// opens a mounted storage container when a player right-clicks it on a moving
/// contraption.
pub fn handle_interact(player: &Arc<Player>, data: &[u8]) {
    // Wire format: nullable(HAND) -> i32 target -> i64 localPos -> VarInt face.
    let Some(&has_hand) = data.first() else {
        return;
    };
    let (hand, offset) = if has_hand != 0 {
        let Some(&is_main) = data.get(1) else {
            return;
        };
        (
            if is_main != 0 {
                Hand::Right
            } else {
                Hand::Left
            },
            2usize,
        )
    } else {
        (Hand::Right, 1usize)
    };
    let Some(target_bytes) = data.get(offset..offset + 4) else {
        return;
    };
    let Ok(target_arr): Result<[u8; 4], _> = target_bytes.try_into() else {
        return;
    };
    let target = i32::from_be_bytes(target_arr);
    let Some(local_pos) = read_block_pos(data, offset + 4) else {
        return;
    };

    let world = player.world();
    let Some(entity) = world.get_entity_by_id(target) else {
        return;
    };
    let Some(contraption) = entity
        .cast_any()
        .downcast_ref::<ControlledContraptionEntity>()
    else {
        return;
    };
    let (inventory, title, open_sound, global_pos, max_dist_sq) = {
        let data = contraption
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if data.disassembled {
            return;
        }
        let Some((inventory, title, open_sound)) = storage_to_open(&data, local_pos) else {
            return;
        };
        let bounds_extra =
            f64::from((data.bounds[3] - data.bounds[0]).max(data.bounds[4] - data.bounds[1]));
        let max_dist = 4.5 + 10.0 + bounds_extra;
        let local_center = Vector3::new(
            f64::from(local_pos.0.x) + 0.5,
            f64::from(local_pos.0.y) + 0.5,
            f64::from(local_pos.0.z) + 0.5,
        );
        let global_pos = to_global_vec(
            data.anchor,
            f64::from(data.angle),
            data.rotation_axis,
            local_center,
        );
        (
            inventory,
            title,
            open_sound,
            global_pos,
            max_dist * max_dist,
        )
    };
    if player
        .position()
        .squared_distance_to_vec(&contraption.entity.pos.load())
        > max_dist_sq
    {
        return;
    }
    let factory = MountedScreenFactory { inventory, title };
    if player.open_handled_screen(&factory, None).is_some() {
        world.play_sound_fine(open_sound, SoundCategory::Blocks, &global_pos, 0.5, 1.0);
        player.swing_hand(hand, true);
    }
}

fn cancel_all_actors(world: &Arc<World>, actors: &mut [ActorState]) {
    for actor in actors {
        if let Some(pos) = actor.breaking_pos.take()
            && actor.progress != 0
        {
            world.set_block_destroy_stage(actor.breaker_id, pos, -1);
        }
        actor.progress = 0;
        actor.ticks_until_next_progress = 0;
        actor.stall = false;
        actor.position = None;
        actor.motion = Vector3::new(0.0, 0.0, 0.0);
        actor.relative_motion = Vector3::new(0.0, 0.0, 0.0);
    }
}

/// `AbstractContraptionEntity.tickActors` + `BlockBreakingMovementBehaviour`
/// for one drill or saw actor.
#[expect(clippy::too_many_arguments)]
fn tick_one_actor(
    world: &Arc<World>,
    actor: &mut ActorState,
    storages: &[Arc<MountedInventory>],
    anchor: BlockPos,
    angle: f32,
    angle_delta: f32,
    axis: Axis,
    bearing_facing: BlockDirection,
) {
    let Some(facing) = facing_of(actor.state_id) else {
        return;
    };
    let facing_offset = facing.to_offset().to_f64();
    let active_offset = facing_offset * actor.kind.active_offset_scale();
    let local_center = Vector3::new(
        f64::from(actor.local_pos.0.x) + 0.5 + active_offset.x,
        f64::from(actor.local_pos.0.y) + 0.5 + active_offset.y,
        f64::from(actor.local_pos.0.z) + 0.5 + active_offset.z,
    );
    let actor_pos = to_global_vec(anchor, f64::from(angle), axis, local_center);
    let grid_pos = block_pos_containing(actor_pos);

    // Short-circuit when stalled, matching `AbstractContraptionEntity.tickActors`:
    // `motion` and `relative_motion` keep their pre-stall values while breaking.
    let new_pos_visited = !actor.stall
        && should_actor_trigger(
            actor,
            actor_pos,
            grid_pos,
            angle,
            angle_delta,
            axis,
            bearing_facing,
            active_offset,
        );
    actor.position = Some(actor_pos);

    // Saws, harvesters, and ploughs do not act while moving backwards.
    let active = match actor.kind {
        ActorKind::Drill => true,
        ActorKind::Saw | ActorKind::Harvester | ActorKind::Plough => {
            !is_vec_pointing_towards(actor.relative_motion, facing.opposite())
        }
    };
    if !active {
        return;
    }

    if new_pos_visited && !actor.stall {
        if actor.kind == ActorKind::Harvester {
            harvest_at(world, grid_pos, storages);
        } else {
            visit_new_position(world, actor, grid_pos, facing, angle, axis);
        }
        actor.first_movement = false;
    }

    if actor.kind != ActorKind::Harvester {
        tick_breaker(world, actor, storages, block_pos_containing(actor_pos));
    }
}

#[expect(clippy::too_many_arguments)]
fn should_actor_trigger(
    actor: &mut ActorState,
    actor_pos: Vector3<f64>,
    grid_pos: BlockPos,
    angle: f32,
    angle_delta: f32,
    axis: Axis,
    bearing_facing: BlockDirection,
    active_offset: Vector3<f64>,
) -> bool {
    let Some(previous) = actor.position else {
        return false;
    };
    actor.motion = actor_pos - previous;
    actor.relative_motion = rotate_vec(actor.motion, -f64::from(angle), axis);
    if block_pos_containing(previous) != grid_pos
        || (actor.relative_motion.length_squared() > 0.0 && actor.first_movement)
    {
        return true;
    }
    // `ControlledContraptionEntity.shouldActorTrigger`: an actor right on the
    // rotation axis pointing along it still triggers periodically while turning.
    let off_axis_offset = match axis {
        Axis::X => active_offset.y != 0.0 || active_offset.z != 0.0,
        Axis::Y => active_offset.x != 0.0 || active_offset.z != 0.0,
        Axis::Z => active_offset.x != 0.0 || active_offset.y != 0.0,
    };
    let on_same_axis = match axis {
        Axis::X => actor.local_pos.0.y == 0 && actor.local_pos.0.z == 0,
        Axis::Y => actor.local_pos.0.x == 0 && actor.local_pos.0.z == 0,
        Axis::Z => actor.local_pos.0.x == 0 && actor.local_pos.0.y == 0,
    };
    if off_axis_offset || !on_same_axis {
        return false;
    }
    let scale = f64::from(angle_delta) / 360.0;
    actor.motion = bearing_facing.to_offset().to_f64() * scale;
    actor.relative_motion = actor.motion;
    if actor.stationary_timer > 0 {
        actor.stationary_timer -= 1;
        false
    } else {
        actor.stationary_timer = 20;
        true
    }
}

/// `BlockBreakingMovementBehaviour.visitNewPosition` + `Saw`/`Plough`.
fn visit_new_position(
    world: &Arc<World>,
    actor: &mut ActorState,
    pos: BlockPos,
    facing: BlockDirection,
    angle: f32,
    axis: Axis,
) {
    let (_, state) = world.get_block_and_state(&pos);
    if !state.is_solid() && actor.kind != ActorKind::Plough {
        damage_entities(world, pos, &actor.relative_motion);
    }
    if can_break_actor(world, &pos, actor.kind).is_some() {
        actor.breaking_pos = Some(pos);
        actor.progress = 0;
        actor.ticks_until_next_progress = 0;
        actor.stall = true;
    }
    // `PloughMovementBehaviour.visitNewPosition`: tills dirt/grass/path below.
    if actor.kind == ActorKind::Plough {
        plough_till_below(world, pos);
    }
    // A saw pointing vertically does not cut blocks.
    if actor.kind == ActorKind::Saw && actor.breaking_pos.is_some() {
        let rot = rotate_vec(facing.to_offset().to_f64(), f64::from(angle), axis);
        if nearest_direction(rot).to_axis() == Axis::Y {
            actor.breaking_pos = None;
            actor.stall = false;
        }
    }
}

/// `PloughMovementBehaviour`: hoes `dirt`, `grass_block` and `dirt_path`
/// under `pos` into farmland (or coarse dirt into dirt).
fn plough_till_below(world: &Arc<World>, pos: BlockPos) {
    let below = pos.down();
    let (block, _) = world.get_block_and_state(&below);
    let above_empty = world
        .get_block_state(&pos)
        .get_block_collision_shapes()
        .next()
        .is_none();
    if !above_empty {
        return;
    }
    let next =
        if block == &Block::DIRT || block == &Block::GRASS_BLOCK || block == &Block::DIRT_PATH {
            Block::FARMLAND.default_state.id
        } else if block == &Block::COARSE_DIRT {
            Block::DIRT.default_state.id
        } else {
            return;
        };
    world.set_block_state(&below, next, BlockFlags::NOTIFY_ALL);
    world.play_sound_fine(
        Sound::ItemHoeTill,
        SoundCategory::Blocks,
        &below.to_centered_f64(),
        1.0,
        1.0,
    );
}

/// `HarvesterMovementBehaviour.visitNewPosition`: harvests mature crops
/// (replanting at age 0 and subtracting one seed) as well as sugar cane,
/// kelp, bamboo, vines, mushrooms, flowers, grass, and leaves.
fn harvest_at(world: &Arc<World>, pos: BlockPos, storages: &[Arc<MountedInventory>]) {
    let (block, state) = world.get_block_and_state(&pos);
    if state.is_air() || mods::block_has_tag(block, "create:non_harvestable") {
        return;
    }
    let crop_replant = harvest_crop_replant(block, state.id);
    let valid_other = crop_replant.is_none() && is_valid_harvest_other(block, state);
    if crop_replant.is_none() && !valid_other {
        return;
    }
    let seed_item = crop_seed_item(block);
    let mut seed_subtracted = crop_replant.is_none();
    let effect_chance = if block.has_tag(&tag::Block::MINECRAFT_LEAVES) {
        0.45
    } else {
        1.0
    };
    let at = pos.to_centered_f64();
    breaking::destroy_block_as(world, pos, effect_chance, &mut |mut stack| {
        if !seed_subtracted
            && let Some(seed) = seed_item
            && stack.item.id == seed.id
        {
            stack.decrement(1);
            seed_subtracted = true;
        }
        if stack.is_empty() {
            return;
        }
        let remainder = insert_into_storages(storages, stack);
        if !remainder.is_empty() {
            world.drop_stack_at(at, Vector3::new(0.0, 0.0, 0.0), remainder);
        }
    });
    if let Some(replanted) = crop_replant {
        world.set_block_state(&pos, replanted, BlockFlags::NOTIFY_ALL);
    }
}

/// Returns the replanted `BlockStateId` if `(block, state)` is a mature
/// replantable crop (`HarvesterMovementBehaviour.isValidCrop` + `cutCrop`).
fn harvest_crop_replant(block: &Block, state: BlockStateId) -> Option<BlockStateId> {
    let (max_age, reset_age) = match block.name {
        "wheat" | "carrots" | "potatoes" => ("7", "0"),
        "beetroots" | "nether_wart" => ("3", "0"),
        "sweet_berry_bush" => ("3", "1"),
        "cocoa" => ("2", "0"),
        "torchflower_crop" => ("1", "0"),
        _ => return None,
    };
    let props = block.properties(state)?.to_props();
    let is_mature = props.iter().any(|(k, v)| *k == "age" && *v == max_age);
    if !is_mature {
        return None;
    }
    let next_props: Vec<(&str, &str)> = props
        .iter()
        .map(|(k, v)| (*k, if *k == "age" { reset_age } else { *v }))
        .collect();
    Some(block.from_properties(&next_props).to_state_id(block))
}

fn crop_seed_item(block: &Block) -> Option<&'static pumpkin_data::item::Item> {
    use pumpkin_data::item::Item;
    match block.name {
        "wheat" => Some(&Item::WHEAT_SEEDS),
        "carrots" => Some(&Item::CARROT),
        "potatoes" => Some(&Item::POTATO),
        "beetroots" => Some(&Item::BEETROOT_SEEDS),
        "nether_wart" => Some(&Item::NETHER_WART),
        "sweet_berry_bush" => Some(&Item::SWEET_BERRIES),
        "cocoa" => Some(&Item::COCOA_BEANS),
        "torchflower_crop" => Some(&Item::TORCHFLOWER_SEEDS),
        _ => None,
    }
}

/// `HarvesterMovementBehaviour.isValidOther`.
fn is_valid_harvest_other(block: &Block, state: &BlockState) -> bool {
    if block == &Block::SUGAR_CANE
        || block == &Block::BAMBOO
        || block == &Block::KELP
        || block == &Block::KELP_PLANT
        || block.has_tag(&tag::Block::MINECRAFT_LEAVES)
    {
        return true;
    }
    if state.get_block_collision_shapes().next().is_some() {
        return false;
    }
    if block.has_tag(&tag::Block::MINECRAFT_FLOWERS)
        || block.has_tag(&tag::Block::MINECRAFT_REPLACEABLE_BY_TREES)
        || matches!(
            block.name,
            "brown_mushroom"
                | "red_mushroom"
                | "crimson_fungus"
                | "warped_fungus"
                | "short_grass"
                | "tall_grass"
                | "fern"
                | "large_fern"
                | "dead_bush"
                | "seagrass"
                | "tall_seagrass"
                | "weeping_vines"
                | "weeping_vines_plant"
                | "twisting_vines"
                | "twisting_vines_plant"
                | "cave_vines"
                | "cave_vines_plant"
        )
    {
        return true;
    }
    false
}

/// `BlockBreakingMovementBehaviour.tickBreaker`.
fn tick_breaker(
    world: &Arc<World>,
    actor: &mut ActorState,
    storages: &[Arc<MountedInventory>],
    tool_pos: BlockPos,
) {
    let Some(breaking_pos) = actor.breaking_pos else {
        actor.stall = false;
        return;
    };
    if actor.relative_motion.length_squared() == 0.0 {
        actor.stall = false;
        return;
    }
    if actor.ticks_until_next_progress > 0 {
        actor.ticks_until_next_progress -= 1;
        return;
    }
    let Some(state_id) = can_break_actor(world, &breaking_pos, actor.kind) else {
        if actor.progress != 0 {
            world.set_block_destroy_stage(actor.breaker_id, breaking_pos, -1);
        }
        actor.breaking_pos = None;
        actor.progress = 0;
        actor.stall = false;
        return;
    };
    let state = BlockState::from_id(state_id);
    let block = Block::from_state_id(state_id);
    let hardness = state.hardness;
    let break_speed = (animation_speed(&actor.motion) / 500.0).clamp(1.0 / 128.0, 16.0);
    let step = if hardness <= 0.0 {
        10
    } else {
        ((break_speed / hardness) as i32).clamp(1, 10 - actor.progress)
    };
    actor.progress = (actor.progress + step).min(10);
    let at = breaking_pos.to_centered_f64();
    world.play_sound_fine(
        breaking::hit_sound(block),
        SoundCategory::Blocks,
        &at,
        0.25,
        1.0,
    );
    if actor.progress < 10 {
        actor.ticks_until_next_progress = (hardness / break_speed) as i32;
        world.set_block_destroy_stage(actor.breaker_id, breaking_pos, actor.progress as i8);
        return;
    }
    world.set_block_destroy_stage(actor.breaker_id, breaking_pos, -1);
    actor.breaking_pos = None;
    actor.progress = 0;
    actor.stall = false;

    breaking::destroy_block_as(world, breaking_pos, 1.0, &mut |stack| {
        let remainder = insert_into_storages(storages, stack);
        if remainder.is_empty() {
            return;
        }
        let mut random = rand::rng();
        let drop_pos = Vector3::new(
            at.x + random.random_range(-0.125..0.125),
            at.y + random.random_range(-0.125..0.125),
            at.z + random.random_range(-0.125..0.125),
        );
        world.drop_stack_at(drop_pos, Vector3::new(0.0, 0.0, 0.0), remainder);
    });
    if actor.kind == ActorKind::Saw && !block.has_tag(&tag::Block::MINECRAFT_LEAVES) {
        saw::cut_tree_with(
            world,
            tool_pos,
            breaking_pos,
            state_id,
            &mut |drop_at, motion, stack| {
                let remainder = insert_into_storages(storages, stack);
                if !remainder.is_empty() {
                    world.drop_stack_at(drop_at.to_centered_f64(), motion, remainder);
                }
            },
        );
    }
}

fn can_break_actor(world: &Arc<World>, pos: &BlockPos, kind: ActorKind) -> Option<BlockStateId> {
    let (block, state) = world.get_block_and_state(pos);
    if !breaking::is_breakable(block, state) {
        return None;
    }
    match kind {
        ActorKind::Drill => {
            if state.get_block_collision_shapes().next().is_none()
                || mods::block_has_tag(block, "create:tracks")
            {
                return None;
            }
        }
        ActorKind::Saw => {
            if !saw::is_sawable(block, state) {
                return None;
            }
        }
        ActorKind::Harvester => return None,
        ActorKind::Plough => {
            if world.get_block(&pos.down()) == &Block::FARMLAND
                || block == &Block::BUBBLE_COLUMN
                || mods::block_has_tag(block, "create:plough_blacklist")
            {
                return None;
            }
            if !mods::block_has_tag(block, "create:plough_whitelist")
                && !mods::block_has_tag(block, "create:tracks")
                && state.get_block_collision_shapes().next().is_some()
            {
                return None;
            }
        }
    }
    Some(state.id)
}

/// `MovementContext.getAnimationSpeed`.
fn animation_speed(motion: &Vector3<f64>) -> f32 {
    let length = -motion.length();
    if length.abs() < 0.001_953_125 {
        return 0.0;
    }
    let scaled = (length * 1000.0 + 100.0 * length.signum()) as i32;
    ((scaled / 100) * 100).abs() as f32
}

/// `BlockBreakingMovementBehaviour.damageEntities`.
fn damage_entities(world: &Arc<World>, pos: BlockPos, relative_motion: &Vector3<f64>) {
    let damage = (6.0 * relative_motion.length().powf(0.4) + 1.0).clamp(2.0, 10.0) as f32;
    for entity in world.get_entities_at_box(&BoundingBox::from_block(&pos)) {
        if entity.get_item_entity().is_some()
            || entity.cast_any().is::<ControlledContraptionEntity>()
        {
            continue;
        }
        entity.damage(entity.as_ref(), damage, DamageType::GENERIC);
    }
}

/// `Contraption.addBlocksToWorld`.
fn place_blocks_into_world(
    world: &Arc<World>,
    blocks: &[ContraptionBlock],
    storages: &[Arc<MountedInventory>],
    transform: StructureTransform,
) {
    let turns = transform.turns();
    for non_brittles in [true, false] {
        for entry in blocks {
            let block = Block::from_state_id(entry.state_id);
            let orig_state = BlockState::from_id(entry.state_id);
            if non_brittles == attachment::brittle(block, orig_state) {
                continue;
            }
            let mounted = storages.iter().find(|s| s.local_pos == entry.local_pos);
            let target_pos = transform.apply_pos(entry.local_pos);
            let new_state_id = transform::state(block, entry.state_id, transform.axis, turns);
            let new_state = BlockState::from_id(new_state_id);
            let (_, existing_state) = world.get_block_and_state(&target_pos);
            let can_replace = existing_state.hardness != -1.0
                && (new_state.get_block_collision_shapes().next().is_some()
                    || existing_state.get_block_collision_shapes().next().is_none());
            if !can_replace {
                if let Some(storage) = mounted {
                    storage.drop_all(world, target_pos);
                }
                continue;
            }
            if !existing_state.is_air() && !existing_state.is_liquid() {
                breaking::destroy_block_as(world, target_pos, 1.0, &mut |stack| {
                    world.drop_stack_at(
                        target_pos.to_centered_f64(),
                        Vector3::new(0.0, 0.0, 0.0),
                        stack,
                    );
                });
            }
            world.set_block_state(&target_pos, new_state_id, BlockFlags::NOTIFY_ALL);
            if let Some(saved) = &entry.nbt {
                let mut nbt = saved.clone();
                // `KineticBlockEntity.read(..., wasMoved=true)`: strip stale
                // kinetic & contraption runtime tags before restoring.
                for key in [
                    "Speed",
                    "Source",
                    "Network",
                    "NeedsSpeedUpdate",
                    "Running",
                    "Angle",
                    "HourAngle",
                    "MinuteAngle",
                    "LastGenerated",
                ] {
                    nbt.child_tags.remove(key);
                }
                nbt.put_int("x", target_pos.0.x);
                nbt.put_int("y", target_pos.0.y);
                nbt.put_int("z", target_pos.0.z);
                if let Some(restored) = block_entity_from_nbt(&nbt) {
                    if let Some(storage) = mounted
                        && let Some(inv) = Arc::clone(&restored).get_inventory()
                    {
                        storage.write_back_to(inv.as_ref());
                    }
                    world.add_block_entity(Arc::clone(&restored));
                    kinetics::reset(world, &target_pos);
                }
            } else {
                kinetics::reset(world, &target_pos);
            }
        }
    }
}

/// Brings super glue boxes back into the world, turned by `transform`.
fn restore_glue(world: &Arc<World>, glue: &[[f64; 6]], transform: StructureTransform) {
    for &b in glue {
        let c0 = transform.apply_vec(Vector3::new(b[0], b[1], b[2]));
        let c1 = transform.apply_vec(Vector3::new(b[3], b[4], b[5]));
        let bounds = [
            c0.x.min(c1.x).round(),
            c0.y.min(c1.y).round(),
            c0.z.min(c1.z).round(),
            c0.x.max(c1.x).round(),
            c0.y.max(c1.y).round(),
            c0.z.max(c1.z).round(),
        ];
        GlueEntity::spawn(world, GlueKind::Super, bounds);
    }
}

/// `Contraption.writeBlocksCompound` (paletted). A spawn packet carries each
/// block entity's update tag as its data, marked `Legacy` where only the full
/// NBT is there; what is saved carries the full NBT and the update tag.
fn write_blocks_compound(blocks: &[ContraptionBlock], spawn: bool) -> NbtCompound {
    let mut palette_ids: Vec<BlockStateId> = Vec::new();
    let mut palette_index: FxHashMap<BlockStateId, i32> = FxHashMap::default();
    let mut block_list = Vec::with_capacity(blocks.len());

    for entry in blocks {
        let id = *palette_index.entry(entry.state_id).or_insert_with(|| {
            let idx = palette_ids.len() as i32;
            palette_ids.push(entry.state_id);
            idx
        });
        let mut comp = NbtCompound::new();
        comp.put_long("Pos", entry.local_pos.as_long());
        comp.put_int("State", id);
        if spawn && let Some(update) = &entry.update_tag {
            comp.put_compound("Data", update.clone());
        } else if let Some(nbt) = &entry.nbt {
            comp.put_compound("Data", nbt.clone());
            if spawn {
                comp.put_bool("Legacy", true);
            }
        }
        if !spawn && let Some(update) = &entry.update_tag {
            comp.put_compound("UpdateTag", update.clone());
        }
        block_list.push(NbtTag::Compound(comp));
    }

    let palette_nbt: Vec<NbtTag> = palette_ids.into_iter().map(block_state_to_nbt).collect();

    let mut compound = NbtCompound::new();
    compound.put("Palette", NbtTag::List(palette_nbt));
    compound.put("BlockList", NbtTag::List(block_list));
    compound
}

/// `Contraption.readBlocksCompound`: the blocks as `write_blocks_compound`
/// saved them, their block entities' NBT and update tags.
fn read_blocks_compound(compound: &NbtCompound) -> Option<Vec<ContraptionBlock>> {
    let palette = compound.get_list("Palette")?;
    // Keep palette indices aligned by substituting air for unknown blocks
    // (matching `Contraption.readBlocksCompound` / `NbtUtils.readBlockState`).
    let states: Vec<BlockStateId> = palette
        .iter()
        .map(|entry| match entry {
            NbtTag::Compound(state) => nbt_to_block_state(state).unwrap_or(BlockStateId::AIR),
            _ => BlockStateId::AIR,
        })
        .collect();
    let mut blocks = Vec::new();
    for entry in compound.get_list("BlockList")? {
        let NbtTag::Compound(entry) = entry else {
            continue;
        };
        let state_id = *states.get(usize::try_from(entry.get_int("State")?).ok()?)?;
        blocks.push(ContraptionBlock {
            local_pos: BlockPos::from_i64(entry.get_long("Pos")?),
            state_id,
            nbt: entry.get_compound("Data").cloned(),
            update_tag: entry.get_compound("UpdateTag").cloned(),
        });
    }
    Some(blocks)
}

/// A block's place along `axis`, and its squared distance from it.
fn split_along(at: &Vector3<i32>, axis: Axis) -> (i32, i32) {
    let (along, across) = match axis {
        Axis::X => (at.x, [at.y, at.z]),
        Axis::Y => (at.y, [at.x, at.z]),
        Axis::Z => (at.z, [at.x, at.y]),
    };
    (along, across.iter().map(|value| value * value).sum())
}

/// `BearingSlowdownController.Rotate90`: `at` turned a quarter turn about
/// `axis` through the origin.
const fn quarter_turn(at: &Vector3<i32>, axis: Axis) -> Vector3<i32> {
    match axis {
        Axis::X => Vector3::new(at.x, -at.z, at.y),
        Axis::Y => Vector3::new(at.z, at.y, -at.x),
        Axis::Z => Vector3::new(-at.y, at.x, at.z),
    }
}

/// `NbtUtils.writeBlockState`.
pub(in crate::mods::create) fn block_state_to_nbt(id: BlockStateId) -> NbtTag {
    let block = Block::from_state_id(id);
    let mut comp = NbtCompound::new();
    let name = if block.name.contains(':') {
        block.name.to_owned()
    } else {
        format!("minecraft:{}", block.name)
    };
    comp.put_string("Name", name);
    let modded = mods::state_props(id);
    let vanilla = block
        .properties(id)
        .map_or_else(Vec::new, |props| props.to_props());
    let props: Vec<(&str, &str)> = if modded.is_empty() {
        vanilla.iter().map(|(k, v)| (*k, *v)).collect()
    } else {
        modded.to_vec()
    };
    if !props.is_empty() {
        let mut props_comp = NbtCompound::new();
        for (k, v) in props {
            props_comp.put_string(k, v.to_owned());
        }
        comp.put_compound("Properties", props_comp);
    }
    NbtTag::Compound(comp)
}

/// `NbtUtils.readBlockState`: resolves `Name` and applies known valid
/// `Properties` without panicking on partial, extra, or unknown keys.
pub(in crate::mods::create) fn nbt_to_block_state(nbt: &NbtCompound) -> Option<BlockStateId> {
    let name = nbt.get_string("Name")?;
    let block = Block::from_registry_key(name)
        .or_else(|| name.strip_prefix("minecraft:").and_then(Block::from_name))?;
    let Some(props_nbt) = nbt.get_compound("Properties") else {
        return Some(block.default_state.id);
    };
    let pairs: Vec<(&str, &str)> = props_nbt
        .child_tags
        .iter()
        .filter_map(|(k, v)| v.extract_string().map(|s| (&**k, s)))
        .collect();
    if pairs.is_empty() {
        return Some(block.default_state.id);
    }
    let modded_defaults = mods::state_props(block.default_state.id);
    if !modded_defaults.is_empty() || block.name.contains(':') {
        if let Some(state) = mods::state_with(block, &pairs) {
            return Some(state.id);
        }
        let mut merged: Vec<(&str, &str)> = modded_defaults.to_vec();
        for (k, v) in pairs {
            if let Some(idx) = merged.iter().position(|(key, _)| *key == k) {
                let prev = merged[idx].1;
                merged[idx].1 = v;
                if mods::state_with(block, &merged).is_none() {
                    merged[idx].1 = prev;
                }
            }
        }
        return Some(mods::state_with(block, &merged).map_or(block.default_state.id, |s| s.id));
    }
    let Some(default_props) = block.properties(block.default_state.id) else {
        return Some(block.default_state.id);
    };
    let mut target: Vec<(&str, String)> = default_props
        .to_props()
        .into_iter()
        .map(|(k, v)| (k, v.to_owned()))
        .collect();
    for (k, v) in pairs {
        if let Some(slot) = target.iter_mut().find(|(key, _)| *key == k) {
            let valid_value = block.states.iter().any(|state| {
                block
                    .properties(state.id)
                    .is_some_and(|p| p.to_props().iter().any(|(pk, pv)| *pk == k && *pv == v))
            });
            if valid_value {
                v.clone_into(&mut slot.1);
            }
        }
    }
    let target_refs: Vec<(&str, &str)> = target.iter().map(|(k, v)| (*k, v.as_str())).collect();
    for state in block.states {
        if let Some(props) = block.properties(state.id) {
            let state_props = props.to_props();
            if target_refs
                .iter()
                .all(|(k, v)| state_props.iter().any(|(pk, pv)| pk == k && pv == v))
            {
                return Some(state.id);
            }
        }
    }
    Some(block.default_state.id)
}

/// Tight block bounding box (for `ElevatorContraption`, which does not rotate).
fn tight_bounds(blocks: &[ContraptionBlock]) -> [f32; 6] {
    if blocks.is_empty() {
        return [0.0; 6];
    }
    let (mut min_x, mut min_y, mut min_z) = (i32::MAX, i32::MAX, i32::MAX);
    let (mut max_x, mut max_y, mut max_z) = (i32::MIN, i32::MIN, i32::MIN);
    for entry in blocks {
        min_x = min_x.min(entry.local_pos.0.x);
        min_y = min_y.min(entry.local_pos.0.y);
        min_z = min_z.min(entry.local_pos.0.z);
        max_x = max_x.max(entry.local_pos.0.x + 1);
        max_y = max_y.max(entry.local_pos.0.y + 1);
        max_z = max_z.max(entry.local_pos.0.z + 1);
    }
    [
        min_x as f32,
        min_y as f32,
        min_z as f32,
        max_x as f32,
        max_y as f32,
        max_z as f32,
    ]
}

fn read_vec3_nbt(nbt: &NbtCompound, key: &str) -> Option<Vector3<f64>> {
    let list = nbt.get_list(key)?;
    if list.len() < 3 {
        return None;
    }
    Some(Vector3::new(
        list[0].extract_double()?,
        list[1].extract_double()?,
        list[2].extract_double()?,
    ))
}

fn read_actors_map(saved: &NbtCompound) -> FxHashMap<BlockPos, NbtCompound> {
    let mut map = FxHashMap::default();
    for tag in saved.get_list("Actors").unwrap_or(&[]) {
        if let Some(comp) = tag.extract_compound()
            && let Some(pos) = nbt_block_pos(comp, "Pos")
        {
            map.insert(pos, comp.clone());
        }
    }
    map
}

fn apply_actor_nbt(actor: &mut ActorState, comp: &NbtCompound) {
    if let Some(motion) = read_vec3_nbt(comp, "Motion") {
        actor.motion = motion;
    }
    if let Some(rel) = read_vec3_nbt(comp, "RelativeMotion") {
        actor.relative_motion = rel;
    }
    actor.position = read_vec3_nbt(comp, "Position");
    actor.stall = comp.get_bool("Stall").unwrap_or(false);
    actor.first_movement = comp.get_bool("FirstMovement").unwrap_or(true);
    if let Some(data) = comp.get_compound("Data") {
        if let Some(id) = data.get_int("BreakerId") {
            actor.breaker_id = id;
        }
        actor.breaking_pos = nbt_block_pos(data, "BreakingPos");
        actor.progress = data.get_int("Progress").unwrap_or(0);
        actor.ticks_until_next_progress = data.get_int("TicksUntilNextProgress").unwrap_or(0);
        actor.stationary_timer = data.get_int("StationaryTimer").unwrap_or(0);
    }
}

/// `Contraption.writeNBT`'s `Actors` list (`MovementContext.writeToNBT`).
fn write_actors_list(actors: &[ActorState]) -> NbtTag {
    NbtTag::List(
        actors
            .iter()
            .map(|actor| {
                let mut comp = NbtCompound::new();
                comp.put(
                    "Pos",
                    NbtTag::IntArray(vec![
                        actor.local_pos.0.x,
                        actor.local_pos.0.y,
                        actor.local_pos.0.z,
                    ]),
                );
                comp.put("Motion", vec3_nbt(actor.motion));
                comp.put("RelativeMotion", vec3_nbt(actor.relative_motion));
                if let Some(pos) = actor.position {
                    comp.put("Position", vec3_nbt(pos));
                }
                comp.put_bool("Stall", actor.stall);
                comp.put_bool("FirstMovement", actor.first_movement);
                let mut data = NbtCompound::new();
                data.put_int("BreakerId", actor.breaker_id);
                if let Some(breaking_pos) = actor.breaking_pos {
                    inventory::write_block_pos(&mut data, "BreakingPos", breaking_pos);
                }
                if actor.progress != 0 {
                    data.put_int("Progress", actor.progress);
                }
                if actor.ticks_until_next_progress != 0 {
                    data.put_int("TicksUntilNextProgress", actor.ticks_until_next_progress);
                }
                if actor.stationary_timer != 0 {
                    data.put_int("StationaryTimer", actor.stationary_timer);
                }
                comp.put_compound("Data", data);
                NbtTag::Compound(comp)
            })
            .collect(),
    )
}

fn vec3_nbt(v: Vector3<f64>) -> NbtTag {
    NbtTag::List(vec![
        NbtTag::Double(v.x),
        NbtTag::Double(v.y),
        NbtTag::Double(v.z),
    ])
}

/// `Contraption.removeBlocksFromWorld`: captures super glue relative to
/// `anchor` and removes the world's glue entities.
fn take_super_glue(world: &World, glue_ids: &[i32], anchor: BlockPos) -> Vec<[f64; 6]> {
    let mut glue = Vec::new();
    let ax = f64::from(anchor.0.x);
    let ay = f64::from(anchor.0.y);
    let az = f64::from(anchor.0.z);
    for &glue_id in glue_ids {
        if let Some(b) = with_glue_by_id(world, glue_id, GlueEntity::bounds) {
            glue.push([
                b[0] - ax,
                b[1] - ay,
                b[2] - az,
                b[3] - ax,
                b[4] - ay,
                b[5] - az,
            ]);
        }
        if let Some(entity) = world.get_entity_by_id(glue_id) {
            world.remove_entity(entity.as_ref());
        }
    }
    glue
}

/// `Contraption.removeBlocksFromWorld`: brittles first so they do not pop off
/// while their support is cleared, preserving waterlogged water.
fn remove_blocks_from_world(world: &Arc<World>, blocks: &[ContraptionBlock], anchor: BlockPos) {
    let remove_flags =
        BlockFlags::NOTIFY_LISTENERS | BlockFlags::FORCE_STATE | BlockFlags::SKIP_DROPS;
    for brittles in [true, false] {
        for entry in blocks {
            let block = Block::from_state_id(entry.state_id);
            let state = BlockState::from_id(entry.state_id);
            if attachment::brittle(block, state) != brittles {
                continue;
            }
            let world_pos = BlockPos(entry.local_pos.0 + anchor.0);
            world.remove_block_entity(&world_pos);
            let replacement = if is_waterlogged(block, entry.state_id) {
                Block::WATER.default_state.id
            } else {
                Block::AIR.default_state.id
            };
            world.set_block_state(&world_pos, replacement, remove_flags);
        }
    }
}

/// `Contraption.expandBoundsAroundAxis`.
fn expand_bounds_around_axis(blocks: &[ContraptionBlock], axis: Axis) -> [f32; 6] {
    let (mut min_x, mut min_y, mut min_z) = (0i32, 0i32, 0i32);
    let (mut max_x, mut max_y, mut max_z) = (1i32, 1i32, 1i32);
    let mut max_dist_sq = 0i32;
    for entry in blocks {
        let p = entry.local_pos.0;
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        min_z = min_z.min(p.z);
        max_x = max_x.max(p.x + 1);
        max_y = max_y.max(p.y + 1);
        max_z = max_z.max(p.z + 1);
        let (a, b) = match axis {
            Axis::X => (p.y, p.z),
            Axis::Y => (p.x, p.z),
            Axis::Z => (p.x, p.y),
        };
        max_dist_sq = max_dist_sq.max(a * a + b * b);
    }
    let radius = (f64::from(max_dist_sq).sqrt().ceil()) as i32;
    let mut lo = [-radius - 1; 3];
    let mut hi = [radius + 2; 3];
    match axis {
        Axis::X => {
            lo[0] = min_x;
            hi[0] = max_x;
        }
        Axis::Y => {
            lo[1] = min_y;
            hi[1] = max_y;
        }
        Axis::Z => {
            lo[2] = min_z;
            hi[2] = max_z;
        }
    }
    [
        lo[0] as f32,
        lo[1] as f32,
        lo[2] as f32,
        hi[0] as f32,
        hi[1] as f32,
        hi[2] as f32,
    ]
}

fn is_waterlogged(block: &Block, state_id: BlockStateId) -> bool {
    if mods::state_prop(state_id, "waterlogged") == Some("true") {
        return true;
    }
    block.properties(state_id).is_some_and(|props| {
        props
            .to_props()
            .iter()
            .any(|(k, v)| *k == "waterlogged" && *v == "true")
    })
}

const fn axis_enum_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "X",
        Axis::Y => "Y",
        Axis::Z => "Z",
    }
}

/// `AbstractContraptionEntity.toGlobalVector`.
fn to_global_vec(
    anchor: BlockPos,
    angle_deg: f64,
    axis: Axis,
    local: Vector3<f64>,
) -> Vector3<f64> {
    let half = Vector3::new(0.5, 0.5, 0.5);
    let turned = rotate_vec(local - half, angle_deg, axis) + half;
    Vector3::new(
        turned.x + f64::from(anchor.0.x),
        turned.y + f64::from(anchor.0.y),
        turned.z + f64::from(anchor.0.z),
    )
}

/// `VecHelper.rotate(Vec3, double deg, Axis)`.
#[must_use]
pub fn rotate_vec(v: Vector3<f64>, deg: f64, axis: Axis) -> Vector3<f64> {
    if deg == 0.0 {
        return v;
    }
    let rad = deg.to_radians();
    let sin = rad.sin();
    let cos = rad.cos();
    match axis {
        Axis::X => Vector3::new(v.x, v.y * cos - v.z * sin, v.z * cos + v.y * sin),
        Axis::Y => Vector3::new(v.x * cos + v.z * sin, v.y, v.z * cos - v.x * sin),
        Axis::Z => Vector3::new(v.x * cos - v.y * sin, v.y * cos + v.x * sin, v.z),
    }
}

/// `VecHelper.isVecPointingTowards(Vec3, Direction)`.
fn is_vec_pointing_towards(v: Vector3<f64>, dir: BlockDirection) -> bool {
    let len_sq = v.length_squared();
    if len_sq == 0.0 {
        return false;
    }
    let d = dir.to_offset().to_f64();
    (v.x * d.x + v.y * d.y + v.z * d.z) / len_sq.sqrt() > 0.125
}

/// `Direction.getNearest(double, double, double)`.
fn nearest_direction(v: Vector3<f64>) -> BlockDirection {
    let mut best = BlockDirection::North;
    let mut best_dot = f64::MIN;
    for dir in BlockDirection::all() {
        let d = dir.to_offset().to_f64();
        let dot = v.x * d.x + v.y * d.y + v.z * d.z;
        if dot > best_dot {
            best_dot = dot;
            best = dir;
        }
    }
    best
}

pub(super) const fn block_pos_containing(v: Vector3<f64>) -> BlockPos {
    BlockPos(Vector3::new(
        v.x.floor() as i32,
        v.y.floor() as i32,
        v.z.floor() as i32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structure_transform_rotates_arm_around_z_like_create() {
        let anchor = BlockPos(Vector3::new(-50, 150, -319));
        let t = StructureTransform::from_angle(anchor, Axis::Z, 90.0);
        assert_eq!(t.angle, 90);
        assert_eq!(t.rotation, Rotation::CounterClockwise90);
        assert_eq!(t.turns(), 1);
        assert_eq!(
            t.apply_pos(BlockPos(Vector3::new(2, 0, 0))),
            BlockPos(Vector3::new(-50, 152, -319))
        );
        assert_eq!(
            t.apply_pos(BlockPos(Vector3::new(-2, 0, 0))),
            BlockPos(Vector3::new(-50, 148, -319))
        );
    }

    #[test]
    fn structure_transform_snaps_negative_quarter_turn() {
        let anchor = BlockPos(Vector3::new(0, 64, 0));
        let t = StructureTransform::from_angle(anchor, Axis::Y, -85.0);
        assert_eq!(t.angle, -90);
        assert_eq!(t.rotation, Rotation::Clockwise90);
        assert_eq!(t.turns(), 3);
        assert_eq!(
            t.apply_pos(BlockPos(Vector3::new(0, 0, 2))),
            BlockPos(Vector3::new(-2, 64, 0))
        );
    }

    #[test]
    fn vanilla_double_chest_on_contraption_opens_as_54_slots() -> Result<(), &'static str> {
        use pumpkin_data::block_properties::HorizontalFacing;
        let mut left_props = ChestLikeProperties::default(&Block::CHEST);
        left_props.facing = HorizontalFacing::North;
        left_props.r#type = ChestType::Left;
        let left_state = left_props.to_state_id(&Block::CHEST);

        let mut right_props = ChestLikeProperties::default(&Block::CHEST);
        right_props.facing = HorizontalFacing::North;
        right_props.r#type = ChestType::Right;
        let right_state = right_props.to_state_id(&Block::CHEST);

        assert_eq!(
            ChestHalf::from_state(left_state),
            Some((ChestHalf::Left, BlockDirection::North))
        );
        assert_eq!(
            ChestHalf::from_state(right_state),
            Some((ChestHalf::Right, BlockDirection::North))
        );

        let left_pos = BlockPos(Vector3::new(0, 0, 0));
        let right_pos = BlockPos(Vector3::new(1, 0, 0)); // North.rotate_clockwise() == East
        let left_inv = Arc::new(MountedInventory {
            local_pos: left_pos,
            title: "Chest".to_owned(),
            open_sound: Sound::BlockChestOpen,
            items: RwLock::new(vec![ItemStack::EMPTY.clone(); 27]),
        });
        let right_inv = Arc::new(MountedInventory {
            local_pos: right_pos,
            title: "Chest".to_owned(),
            open_sound: Sound::BlockChestOpen,
            items: RwLock::new(vec![ItemStack::EMPTY.clone(); 27]),
        });
        let data = ContraptionData {
            controller_pos: BlockPos::ZERO,
            anchor: BlockPos::ZERO,
            facing: BlockDirection::Up,
            rotation_axis: Axis::Y,
            angle: 0.0,
            prev_angle: 0.0,
            angle_delta: 0.0,
            stalled: false,
            arrived: false,
            disassembled: false,
            kind: ContraptionKind::Bearing,
            blocks: vec![
                ContraptionBlock {
                    local_pos: left_pos,
                    state_id: left_state,
                    nbt: None,
                    update_tag: None,
                },
                ContraptionBlock {
                    local_pos: right_pos,
                    state_id: right_state,
                    nbt: None,
                    update_tag: None,
                },
            ],
            actors: Vec::new(),
            storages: vec![left_inv, right_inv],
            seats: Vec::new(),
            glue: Vec::new(),
            bounds: [0.0; 6],
            sail_blocks: 0,
        };
        let (inv, title, _) = storage_to_open(&data, left_pos).ok_or("left half opens")?;
        assert_eq!(inv.size(), 54);
        assert_eq!(title, "Large Chest");
        let (inv2, title2, _) = storage_to_open(&data, right_pos).ok_or("right half opens")?;
        assert_eq!(inv2.size(), 54);
        assert_eq!(title2, "Large Chest");
        Ok(())
    }

    #[test]
    fn mounted_inventory_uses_create_item_slots_codec_and_reads_legacy() {
        let pos = BlockPos::new(1, 2, 3);
        let mut slots = vec![ItemStack::EMPTY.clone(); 27];
        slots[5] = ItemStack::new(12, &pumpkin_data::item::Item::IRON_INGOT);
        let inv = MountedInventory::from_stacks(pos, &Block::CHEST, slots);

        let mut nbt = NbtCompound::new();
        inv.write(&mut nbt);
        assert_eq!(nbt.get_int("size"), Some(27));
        let items = nbt.get_compound("items").unwrap();
        assert_eq!(items.child_tags.len(), 1);
        let slot5 = items.get_compound("5").unwrap();
        assert_eq!(slot5.get_string("id"), Some("minecraft:iron_ingot"));
        assert_eq!(slot5.get_int("count"), Some(12));

        let restored = MountedInventory::read(pos, &Block::CHEST, &nbt).unwrap();
        assert_eq!(restored.size(), 27);
        assert_eq!(restored.get_stack(5).item_count, 12);

        // Legacy ItemStackHandler format still decodes cleanly.
        let mut legacy = NbtCompound::new();
        inventory::write_stacks(
            &[ItemStack::new(4, &pumpkin_data::item::Item::GOLD_INGOT)],
            &mut legacy,
        );
        let from_legacy = MountedInventory::read(pos, &Block::CHEST, &legacy).unwrap();
        assert_eq!(from_legacy.get_stack(0).item_count, 4);
    }

    #[test]
    fn contraption_superglue_and_actors_round_trip_in_create_format() {
        let mut actor = ActorState::new(
            BlockPos::new(1, 0, -2),
            Block::STONE.default_state.id,
            ActorKind::Drill,
        );
        actor.motion = Vector3::new(0.25, 0.0, -0.5);
        actor.position = Some(Vector3::new(10.5, 64.5, -3.5));
        actor.stall = true;
        actor.first_movement = false;
        actor.breaking_pos = Some(BlockPos::new(11, 64, -4));
        actor.progress = 7;
        actor.ticks_until_next_progress = 3;
        actor.stationary_timer = 15;

        let mut saved = NbtCompound::new();
        saved.put("Actors", write_actors_list(&[actor]));
        let actors_map = read_actors_map(&saved);
        let mut restored = ActorState::new(
            BlockPos::new(1, 0, -2),
            Block::STONE.default_state.id,
            ActorKind::Drill,
        );
        apply_actor_nbt(&mut restored, &actors_map[&BlockPos::new(1, 0, -2)]);
        assert!(restored.stall);
        assert!(!restored.first_movement);
        assert_eq!(restored.breaking_pos, Some(BlockPos::new(11, 64, -4)));
        assert_eq!(restored.progress, 7);
        assert_eq!(restored.ticks_until_next_progress, 3);
        assert_eq!(restored.stationary_timer, 15);
        assert_eq!(restored.position, Some(Vector3::new(10.5, 64.5, -3.5)));

        // Superglue writes From/To on disk and is omitted on spawn packets.
        let data = ContraptionData {
            controller_pos: BlockPos::ZERO,
            anchor: BlockPos::ZERO,
            facing: BlockDirection::Up,
            rotation_axis: Axis::Y,
            angle: 0.0,
            prev_angle: 0.0,
            angle_delta: 0.0,
            stalled: false,
            arrived: false,
            disassembled: false,
            kind: ContraptionKind::Bearing,
            blocks: Vec::new(),
            actors: Vec::new(),
            storages: Vec::new(),
            seats: Vec::new(),
            glue: vec![[-1.0, 0.0, -2.0, 2.0, 3.0, 1.0]],
            sail_blocks: 0,
            bounds: [0.0; 6],
        };
        let mut disk = NbtCompound::new();
        write_kept(&mut disk, &data, false);
        assert!(disk.get_list("interactable_positions").is_none());
        let glue_entry = disk.get_list("Superglue").unwrap()[0]
            .extract_compound()
            .unwrap();
        assert!(glue_entry.get_list("From").is_some());
        assert!(glue_entry.get_list("To").is_some());
        let kept = read_kept(&disk, &[]);
        assert_eq!(kept.glue, vec![[-1.0, 0.0, -2.0, 2.0, 3.0, 1.0]]);

        let mut spawn = NbtCompound::new();
        write_kept(&mut spawn, &data, true);
        assert!(spawn.get_list("Superglue").is_none());
        assert!(spawn.get_list("interactable_positions").is_some());
    }

    #[test]
    fn nbt_to_block_state_ignores_unknown_and_invalid_properties_without_panicking() {
        // Propertyless vanilla block with stray property.
        let mut stone = NbtCompound::new();
        stone.put_string("Name", "minecraft:stone".to_owned());
        let mut bad_props = NbtCompound::new();
        bad_props.put_string("bogus", "true".to_owned());
        stone.put_compound("Properties", bad_props);
        assert_eq!(
            nbt_to_block_state(&stone),
            Some(Block::STONE.default_state.id)
        );

        // Vanilla block with valid + invalid property overrides.
        let mut chest = NbtCompound::new();
        chest.put_string("Name", "minecraft:chest".to_owned());
        let mut props = NbtCompound::new();
        props.put_string("facing", "east".to_owned());
        props.put_string("waterlogged", "not_a_bool".to_owned());
        props.put_string("extra_key", "whatever".to_owned());
        chest.put_compound("Properties", props);
        let state = nbt_to_block_state(&chest).unwrap();
        let decoded_props = Block::CHEST.properties(state).unwrap().to_props();
        assert!(
            decoded_props
                .iter()
                .any(|(k, v)| *k == "facing" && *v == "east")
        );
    }
}
