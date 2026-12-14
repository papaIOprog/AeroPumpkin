//! Create's elevator: the pulley that hangs a cabin, the column of floor
//! contacts it travels between, and the contacts themselves.
//!
//! The pulley is a `LinearActuatorBlockEntity` over a pulley's: the cabin is
//! a `create:stationary_contraption` entity that the pulley lets down and
//! draws up by the rope it has let out. A floor is called by powering its
//! contact or from the cabin's controls, and the contact reached powers what
//! stands beside it. `C:` is `com.simibubi.create.content.contraptions`
//! (`elevator`, `pulley`, `piston`) and `com.simibubi.create.content.redstone.contact`.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, BlockStateId, FacingExt, HorizontalFacingExt,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::entity::{ContraptionKind, ControlledContraptionEntity};
use super::gather;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetRedstonePowerArgs,
    GetStateForNeighborUpdateArgs, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnScheduledTickArgs, OnStateReplacedArgs, PlacedArgs, PlayerPlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{
    bool_str, direction_name, facing_of, flag, set_flag, set_props,
};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::packets::read_block_pos;
use crate::net::ClientPlatform;
use crate::world::World;

/// The block entity type of the elevator pulley, as the clients name it.
pub const ELEVATOR_PULLEY: &str = "create:elevator_pulley";
/// The block entity type of the floor contacts of a column an elevator runs on.
pub const ELEVATOR_CONTACT: &str = "create:elevator_contact";
/// The block the redstone contact item places.
pub const REDSTONE_CONTACT: &str = "create:redstone_contact";

/// `AllPackets.CONFIGURE_ELEVATOR_CONTACT`.
pub const CONFIGURE_ELEVATOR_CONTACT: &str = "create:configure_elevator_contact";
/// `AllPackets.REQUEST_FLOOR_LIST`.
pub const REQUEST_FLOOR_LIST: &str = "create:request_floor_list";
/// `AllPackets.UPDATE_ELEVATOR_FLOORS`.
pub const UPDATE_ELEVATOR_FLOORS: &str = "create:update_elevator_floors";
/// `AllPackets.ELEVATOR_SET_FLOOR`.
pub const ELEVATOR_SET_FLOOR: &str = "create:elevator_set_floor";

/// `gui.assembly.exception.no_contacts`.
pub(super) const NO_CONTACTS: &str = "No contacts found on elevator";
/// `gui.assembly.exception.too_many_contacts`.
pub(super) const TOO_MANY_CONTACTS: &str = "Elevator requires exactly one contact";
/// `gui.assembly.exception.column_conflict`.
pub(super) const COLUMN_CONFLICT: &str =
    "Elevator conflicts with another contact column in the same x/z";

/// `CKinetics.maxRopeLength`: the furthest an elevator may hang.
const MAX_ROPE_LENGTH: i32 = 256;
/// `ElevatorContactEditPacket`: the longest names a floor takes.
const SHORT_NAME_CHARS: usize = 4;
const LONG_NAME_CHARS: usize = 90;
/// `BlockEntityConfigurationPacket.maxRange`.
const CONFIGURE_RANGE: f64 = 20.0;
/// `ElevatorTargetFloorPacket.handle`: how far from the cabin a player may
/// pick a floor from, squared.
const FLOOR_SELECTION_RANGE_SQUARED: f64 = 2500.0;
/// `ElevatorPulleyBlockEntity.getMovementSpeed`: the fastest a cabin moves,
/// in blocks a tick.
const MAX_CABIN_SPEED: f32 = 1.99;
/// `setLazyTickRate`: every so many ticks the clients hear the offset.
const SYNC_TICKS: u32 = 3;
/// `convertToLinear`: RPM to blocks a tick.
const BLOCKS_PER_RPM: f32 = 1.0 / 512.0;

/// `ElevatorColumn.ColumnCoords`: the place a column of floor contacts
/// stands, and the way its contacts face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColumnCoords {
    pub x: i32,
    pub z: i32,
    pub side: BlockDirection,
}

impl ColumnCoords {
    /// `relative`: the same column, `anchor` further on.
    #[must_use]
    pub const fn relative(self, anchor: &BlockPos) -> Self {
        Self {
            x: self.x + anchor.0.x,
            z: self.z + anchor.0.z,
            side: self.side,
        }
    }

    /// `contactAt`: the contact of the column at height `y`.
    const fn contact_at(self, y: i32) -> BlockPos {
        BlockPos(Vector3::new(self.x, y, self.z))
    }
}

/// `NBTHelper.writeEnum`: the enum constant's own name.
pub(in crate::mods::create) const fn enum_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Down => "DOWN",
        BlockDirection::Up => "UP",
        BlockDirection::North => "NORTH",
        BlockDirection::South => "SOUTH",
        BlockDirection::West => "WEST",
        BlockDirection::East => "EAST",
    }
}

/// `NBTHelper.readEnum(..., Direction.class)`.
pub(in crate::mods::create) fn direction_enum(name: &str) -> Option<BlockDirection> {
    Some(match name {
        "DOWN" => BlockDirection::Down,
        "UP" => BlockDirection::Up,
        "NORTH" => BlockDirection::North,
        "SOUTH" => BlockDirection::South,
        "WEST" => BlockDirection::West,
        "EAST" => BlockDirection::East,
        _ => return None,
    })
}

/// `ElevatorContraption`'s own data, as the pulley that hangs it reads it.
#[derive(Debug, Clone, Copy)]
pub struct ElevatorData {
    /// `anchor`: where the cabin hung when it was taken.
    pub anchor: BlockPos,
    /// `PulleyContraption.initialOffset`: the rope let out when the cabin
    /// was taken.
    pub initial_offset: i32,
    /// `getGlobalColumn`.
    pub column: ColumnCoords,
    /// How far above the anchor the cabin's contact is.
    pub contact_y_offset: i32,
    pub max_contact_y: i32,
    pub min_contact_y: i32,
    /// `arrived`.
    pub arrived: bool,
}

// ---------------------------------------------------------------------------
// Columns (`ElevatorColumn`).
// ---------------------------------------------------------------------------

/// `ElevatorColumn.LOADED_COLUMNS`, for one world: the columns by their
/// coordinates.
#[derive(Debug, Default)]
pub struct Columns {
    columns: HashMap<ColumnCoords, ElevatorColumn>,
}

/// One column of floor contacts: its floors, the floor called, and whether
/// an elevator runs on it.
#[derive(Debug, Default)]
struct ElevatorColumn {
    /// The floors' heights, lowest first.
    contacts: Vec<i32>,
    targeted_y: i32,
    target_available: bool,
    active: bool,
}

fn columns(world: &World) -> MutexGuard<'_, Columns> {
    world
        .elevator_columns
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `ElevatorColumn.get`: what the column at `coords` knows, if there is one.
fn read<R>(
    world: &World,
    coords: ColumnCoords,
    read: impl FnOnce(&ElevatorColumn) -> R,
) -> Option<R> {
    columns(world).columns.get(&coords).map(read)
}

/// `ElevatorColumn.getOrCreate`: the column at `coords`, changed.
fn edit<R>(
    world: &World,
    coords: ColumnCoords,
    change: impl FnOnce(&mut ElevatorColumn) -> R,
) -> R {
    let mut columns = columns(world);
    change(columns.columns.entry(coords).or_default())
}

/// `ElevatorColumn.isActive`.
pub(super) fn column_active(world: &Arc<World>, coords: ColumnCoords) -> bool {
    read(world, coords, |column| column.active).unwrap_or(false)
}

/// `ElevatorColumn.get`: whether a column stands at `coords`.
fn column_exists(world: &World, coords: ColumnCoords) -> bool {
    columns(world).columns.contains_key(&coords)
}

/// The floors of the column at `coords`, lowest first.
fn floors(world: &World, coords: ColumnCoords) -> Vec<i32> {
    read(world, coords, |column| column.contacts.clone()).unwrap_or_default()
}

/// The floor contact's block entity at `pos`, for `with`.
fn with_contact<R>(
    world: &Arc<World>,
    pos: &BlockPos,
    with: impl FnOnce(&ElevatorContactBlockEntity) -> R,
) -> Option<R> {
    let entity = world.get_block_entity(pos)?;
    entity
        .as_any()
        .downcast_ref::<ElevatorContactBlockEntity>()
        .map(with)
}

/// `ElevatorColumn.markDirty`: the contacts keep what the column knows, as
/// their NBT says of it.
fn refresh_contacts(world: &Arc<World>, coords: ColumnCoords) {
    let Some((target, called, active)) = read(world, coords, |column| {
        (column.targeted_y, column.target_available, column.active)
    }) else {
        return;
    };
    for y in floors(world, coords) {
        with_contact(world, &coords.contact_at(y), |contact| {
            contact.note_column(world, called.then_some(target), active);
        });
    }
}

/// `ElevatorColumn.target`: the floor called.
fn target(world: &Arc<World>, coords: ColumnCoords, y: i32) {
    edit(world, coords, |column| {
        column.targeted_y = y;
        column.target_available = true;
    });
    refresh_contacts(world, coords);
}

/// `ElevatorColumn.setActive`.
fn set_active(world: &Arc<World>, coords: ColumnCoords, active: bool) {
    edit(world, coords, |column| column.active = active);
    refresh_contacts(world, coords);
    check_empty(world, coords);
}

/// `ElevatorColumn.add`.
fn add_contact(world: &Arc<World>, coords: ColumnCoords, y: i32) {
    edit(world, coords, |column| {
        if !column.contacts.contains(&y) {
            let at = column.contacts.partition_point(|&other| other <= y);
            column.contacts.insert(at, y);
        }
    });
    refresh_contacts(world, coords);
}

/// `ElevatorColumn.remove`.
fn remove_contact(world: &Arc<World>, coords: ColumnCoords, y: i32) {
    edit(world, coords, |column| {
        column.contacts.retain(|&other| other != y);
    });
    check_empty(world, coords);
}

/// `ElevatorColumn.checkEmpty`: a column without a contact and without an
/// elevator on it is forgotten.
fn check_empty(world: &Arc<World>, coords: ColumnCoords) {
    let mut columns = columns(world);
    if columns
        .columns
        .get(&coords)
        .is_some_and(|column| column.contacts.is_empty() && !column.active)
    {
        columns.columns.remove(&coords);
    }
}

/// `ElevatorContraption.getCurrentTargetY`: the floor called on the cabin's
/// column, when it is one the cabin can reach.
fn current_target_y(world: &Arc<World>, elevator: &ElevatorData) -> Option<i32> {
    let called = read(world, elevator.column, |column| {
        column.target_available.then_some(column.targeted_y)
    })
    .flatten();
    called.filter(|&y| (elevator.min_contact_y..=elevator.max_contact_y).contains(&y))
}

/// `ElevatorContraption.broadcastFloorData` over `ElevatorColumn.floorReached`:
/// every contact of the column shows `floor` as the one the cabin is at.
fn floor_reached(world: &Arc<World>, coords: ColumnCoords, floor: &str) {
    for y in floors(world, coords) {
        with_contact(world, &coords.contact_at(y), |contact| {
            contact.show_floor(world, floor);
        });
    }
}

/// `ElevatorColumn.compileNamesList`: each floor's height and names.
fn names_list(world: &Arc<World>, coords: ColumnCoords) -> Vec<(i32, String, String)> {
    let mut list = Vec::new();
    for y in floors(world, coords) {
        if let Some((short, long)) = with_contact(
            world,
            &coords.contact_at(y),
            ElevatorContactBlockEntity::names,
        ) {
            list.push((y, short, long));
        }
    }
    list
}

/// `ElevatorColumn.gatherAll`: every contact of the column becomes an
/// elevator contact, which wakes its block entity up to the column.
fn gather_all(world: &Arc<World>, coords: ColumnCoords) {
    let Some(elevator) = Block::from_registry_key(ELEVATOR_CONTACT) else {
        return;
    };
    for y in world.get_bottom_y()..=world.get_top_y() {
        let pos = coords.contact_at(y);
        if column_coords_at(world, &pos) != Some(coords) {
            continue;
        }
        let (_, old) = world.get_block_and_state(&pos);
        // `BlockHelper.copyProperties`.
        let next = set_props(
            elevator,
            elevator.default_state.id,
            &[
                ("facing", direction_name(coords.side)),
                ("powered", bool_str(flag(old.id, "powered"))),
            ],
        );
        world.set_block_state(&pos, next, BlockFlags::NOTIFY_ALL);
    }
}

/// `ElevatorColumn.initNames`: the floors' short names, numbered.
fn init_names(world: &Arc<World>, coords: ColumnCoords) {
    // A floor without a block entity keeps out of the numbering, as a name
    // that is not a number does.
    let mut names = Vec::new();
    for y in floors(world, coords) {
        names.push(
            with_contact(world, &coords.contact_at(y), |contact| contact.names().0)
                .unwrap_or_else(|| "-".to_owned()),
        );
    }
    for (y, name) in floors(world, coords).iter().zip(numbered(&names)) {
        let Some(name) = name else {
            continue;
        };
        with_contact(world, &coords.contact_at(*y), |contact| {
            let (_, long) = contact.names();
            contact.update_name(world, name.clone(), long);
        });
    }
}

/// `initNames`' numbering of the floors' short names, in order: a name that
/// is a number is kept and counted on from, an unnamed floor gets the next
/// number but one below the next numbered floor, and a numbered floor too
/// close below the one before it loses its name. Gives each floor's new
/// name where it changed.
fn numbered(names: &[String]) -> Vec<Option<String>> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let value_of = |name: &str| name.parse::<i32>().ok();
    let mut numbered: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let mut changed = vec![None; names.len()];
    let mut previous: Option<i32> = None;
    for i in 0..names.len() {
        let mut current: Option<i32> = None;
        if !names[i].is_empty() {
            current = value_of(names[i]);
            if current.is_none() {
                continue;
            }
        }
        if let Some(previous) = previous {
            current = Some(previous + 1);
        }
        let mut next: Option<i32> = None;
        for peek in i + 1..names.len() {
            if let Some(value) = value_of(names[peek]) {
                if current.is_some_and(|number| number >= value) {
                    numbered[peek].clear();
                } else {
                    next = Some(value);
                }
                break;
            }
        }
        let number = current.or_else(|| next.map(|value| value - 1)).unwrap_or(0);
        numbered[i] = number.to_string();
        previous = Some(number);
    }
    for (index, name) in numbered.iter().enumerate() {
        if name != names[index] {
            changed[index] = Some(name.clone());
        }
    }
    changed
}

/// `ElevatorContactBlock.getColumnCoords`: the column the contact at `pos`
/// belongs to, by the way it faces.
fn column_coords_at(world: &Arc<World>, pos: &BlockPos) -> Option<ColumnCoords> {
    let (block, state) = world.get_block_and_state(pos);
    if !is_contact(block) {
        return None;
    }
    Some(ColumnCoords {
        x: pos.0.x,
        z: pos.0.z,
        side: facing_of(state.id)?,
    })
}

fn is_contact(block: &Block) -> bool {
    block.name == REDSTONE_CONTACT || block.name == ELEVATOR_CONTACT
}

/// `RedstoneContactBlock.hasValidContact`: the contact at `pos.relative(direction)`
/// faces this one.
fn has_valid_contact(world: &World, pos: &BlockPos, direction: BlockDirection) -> bool {
    let other = pos.offset(direction.to_offset());
    let (block, state) = world.get_block_and_state(&other);
    is_contact(block) && facing_of(state.id) == Some(direction.opposite())
}

/// `ElevatorContactBlock.scheduleActivation`.
fn schedule_activation(world: &World, pos: &BlockPos, block: &Block) {
    if !world.is_block_tick_scheduled(pos, block) {
        world.schedule_block_tick(block, *pos, 1, TickPriority::Normal);
    }
}

/// `ElevatorContactBlock.callToContactAndUpdate`: the floor at `pos` is
/// called, and the floors called before are not.
fn call_to_contact(
    world: &Arc<World>,
    coords: ColumnCoords,
    state: BlockStateId,
    block: &Block,
    pos: &BlockPos,
    powered: bool,
) {
    let mut state = state;
    if let Some(calling) = set_flag(block, state, "calling", !flag(state, "calling")) {
        world.set_block_state(pos, calling, BlockFlags::NOTIFY_LISTENERS);
    }
    for y in floors(world, coords) {
        let other = coords.contact_at(y);
        if other == *pos {
            continue;
        }
        let (other_block, other_state) = world.get_block_and_state(&other);
        if other_block.name != ELEVATOR_CONTACT {
            continue;
        }
        if let Some(off) = set_flag(other_block, other_state.id, "calling", false) {
            world.set_block_state(
                &other,
                off,
                BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_DROPS,
            );
        }
        schedule_activation(world, &other, other_block);
    }
    if powered {
        state = set_flag(block, state, "powered", true).unwrap_or(state);
    }
    if let Some(on) = set_flag(block, state, "calling", true) {
        world.set_block_state(pos, on, BlockFlags::NOTIFY_LISTENERS);
    }
    world.update_neighbors(pos, None);
    target(world, coords, pos.0.y);
}

/// A redstone signal that is all or nothing.
const fn signal(on: bool) -> u8 {
    if on { 15 } else { 0 }
}

/// `BlockHelper.copyProperties` from a contact of one kind to the default
/// state of the other.
fn other_contact(from: &Block, state: BlockStateId, to: &Block) -> BlockStateId {
    let _ = from;
    set_props(
        to,
        to.default_state.id,
        &[
            (
                "facing",
                direction_name(facing_of(state).unwrap_or(BlockDirection::Up)),
            ),
            ("powered", bool_str(flag(state, "powered"))),
        ],
    )
}

/// An elevator contact no column has any more goes back to being a redstone
/// contact, and a redstone contact a column has becomes one: `onWrenched`'s
/// last step and `RedstoneContactItem.getPlacementState`.
fn swap_contact_kind(world: &Arc<World>, block: &Block, pos: &BlockPos) {
    let state = world.get_block_state_id(pos);
    let Some(facing) = facing_of(state) else {
        return;
    };
    let (to, wants_column) = if block.name == REDSTONE_CONTACT {
        (ELEVATOR_CONTACT, true)
    } else {
        (REDSTONE_CONTACT, false)
    };
    let Some(to) = Block::from_registry_key(to) else {
        return;
    };
    let in_column = facing.is_horizontal()
        && column_exists(
            world,
            ColumnCoords {
                x: pos.0.x,
                z: pos.0.z,
                side: facing,
            },
        );
    if in_column == wants_column {
        let next = other_contact(block, state, to);
        world.set_block_state(pos, next, BlockFlags::NOTIFY_ALL);
    }
}

// ---------------------------------------------------------------------------
// The floor contact's block entity (`ElevatorContactBlockEntity`).
// ---------------------------------------------------------------------------

/// `ElevatorContactBlockEntity`: a floor's names, and its place in the
/// column it stands in.
pub struct ElevatorContactBlockEntity {
    position: BlockPos,
    short_name: Mutex<String>,
    long_name: Mutex<String>,
    /// `lastReportedCurrentFloor`.
    last_floor: Mutex<String>,
    /// `DoorControlBehaviour.mode`, by `DoorControl` ordinal.
    door_control: AtomicI32,
    /// `activateBlock`: the pulley asks this contact to power what is
    /// beside it, once.
    activate: AtomicBool,
    column: Mutex<Option<ColumnCoords>>,
    /// What the column knows, as `ColumnTarget` and `ColumnActive` are
    /// written of it.
    column_target: AtomicI32,
    column_called: AtomicBool,
    column_active: AtomicBool,
    /// `ColumnTarget` read before the column was.
    target_from_nbt: Mutex<Option<i32>>,
    /// `deferNameGenerator`.
    defer_names: AtomicBool,
    registered: AtomicBool,
}

/// `DoorControl` enum names, matching Create's `NBTHelper.writeEnum` / `readEnum`.
const DOOR_CONTROL_NAMES: [&str; 6] = ["ALL", "NORTH", "EAST", "SOUTH", "WEST", "NONE"];

fn door_control_to_str(value: i32) -> &'static str {
    usize::try_from(value)
        .ok()
        .and_then(|idx| DOOR_CONTROL_NAMES.get(idx).copied())
        .unwrap_or("ALL")
}

fn door_control_from_nbt(nbt: &NbtCompound) -> i32 {
    if let Some(name) = nbt.get_string("DoorControl") {
        return DOOR_CONTROL_NAMES
            .iter()
            .position(|known| known.eq_ignore_ascii_case(name))
            .map_or(0, |idx| idx as i32);
    }
    // Legacy Pumpkin saves stored the ordinal as an Int.
    nbt.get_int("DoorControl").unwrap_or(0).clamp(0, 5)
}

impl ElevatorContactBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            short_name: Mutex::new(String::new()),
            long_name: Mutex::new(String::new()),
            last_floor: Mutex::new(String::new()),
            door_control: AtomicI32::new(0),
            activate: AtomicBool::new(false),
            column: Mutex::new(None),
            column_target: AtomicI32::new(0),
            column_called: AtomicBool::new(false),
            column_active: AtomicBool::new(false),
            target_from_nbt: Mutex::new(None),
            defer_names: AtomicBool::new(false),
            registered: AtomicBool::new(false),
        }
    }

    /// `read`. A cabin lost with its entity when the server stopped, no
    /// column is running any more: the active flag is not taken over.
    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let contact = Self::new(position);
        *contact
            .short_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_string("ShortName")
            .map(str::to_owned)
            .unwrap_or_default();
        *contact
            .long_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_string("LongName")
            .map(str::to_owned)
            .unwrap_or_default();
        *contact
            .last_floor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_string("LastReportedCurrentFloor")
            .map(str::to_owned)
            .unwrap_or_default();
        contact
            .door_control
            .store(door_control_from_nbt(nbt), Ordering::Relaxed);
        contact
            .activate
            .store(nbt.get_bool("Activate").unwrap_or(false), Ordering::Relaxed);
        contact
            .column_active
            .store(nbt.get("ColumnActive").is_some(), Ordering::Relaxed);
        // The floor the column was called to, which its first tick brings
        // the column back.
        let saved_target = nbt.get_int("ColumnTarget");
        if let Some(target) = saved_target {
            contact.column_target.store(target, Ordering::Relaxed);
            contact.column_called.store(true, Ordering::Relaxed);
        }
        *contact
            .target_from_nbt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = saved_target;
        contact
    }

    /// `getNames`: the floor's short and long name.
    #[must_use]
    fn names(&self) -> (String, String) {
        (
            self.short_name
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            self.long_name
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )
    }

    /// `updateName`.
    fn update_name(&self, world: &Arc<World>, short_name: String, long_name: String) {
        *self
            .short_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = short_name;
        *self
            .long_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = long_name;
        self.defer_names.store(false, Ordering::Relaxed);
        self.tell(world);
    }

    /// `updateDisplayedFloor`.
    fn show_floor(&self, world: &Arc<World>, floor: &str) {
        let mut last = self
            .last_floor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *last == floor {
            return;
        }
        floor.clone_into(&mut last);
        drop(last);
        self.tell(world);
    }

    /// The pulley's request to power what is beside this contact, taken.
    fn take_activation(&self) -> bool {
        self.activate.swap(false, Ordering::Relaxed)
    }

    /// `markDirty`'s share: what the column knows now.
    fn note_column(&self, world: &Arc<World>, called: Option<i32>, active: bool) {
        if let Some(target) = called {
            self.column_target.store(target, Ordering::Relaxed);
        }
        self.column_called
            .store(called.is_some(), Ordering::Relaxed);
        self.column_active.store(active, Ordering::Relaxed);
        self.mark_disk_dirty(world);
    }

    fn mark_disk_dirty(&self, world: &Arc<World>) {
        let mut nbt = NbtCompound::new();
        self.write_internal(&mut nbt);
        world.add_block_entity_nbt(self.position, &nbt);
    }

    fn write_data(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let names = self.names();
        nbt.put_string("ShortName", names.0);
        nbt.put_string("LongName", names.1);
        nbt.put_string(
            "LastReportedCurrentFloor",
            self.last_floor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        // `DoorControlBehaviour.write`: NBTHelper.writeEnum writes a String.
        nbt.put_string(
            "DoorControl",
            door_control_to_str(self.door_control.load(Ordering::Relaxed)).to_owned(),
        );
        if client_packet {
            return;
        }
        nbt.put_bool("Activate", self.activate.load(Ordering::Relaxed));
        if self.column_called.load(Ordering::Relaxed) {
            nbt.put_int("ColumnTarget", self.column_target.load(Ordering::Relaxed));
        }
        if self.column_active.load(Ordering::Relaxed) {
            nbt.put_bool("ColumnActive", true);
        }
    }

    /// `initialize`: the contact joins its column, and brings it the floor
    /// that was called. A block entity's first tick stands in for it.
    fn register(&self, world: &Arc<World>) {
        let Some(coords) = column_coords_at(world, &self.position) else {
            return;
        };
        *self
            .column
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(coords);
        add_contact(world, coords, self.position.0.y);
        if self.names().0.is_empty() {
            self.defer_names.store(true, Ordering::Relaxed);
        }
        let called = self
            .target_from_nbt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        // The saved floor is what a column that has none yet was called to.
        if let Some(called) = called
            && read(world, coords, |column| column.target_available) == Some(false)
        {
            target(world, coords, called);
        }
    }

    /// `ElevatorContactEditPacket.applySettings`.
    fn configured(&self, world: &Arc<World>, short_name: String, long_name: String, door: i32) {
        self.door_control.store(door, Ordering::Relaxed);
        self.update_name(world, short_name, long_name);
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl BlockEntity for ElevatorContactBlockEntity {
    /// `ElevatorContactBlockEntity.tick`: the names are numbered once the
    /// column has gathered its contacts.
    fn tick(&self, world: &Arc<World>) {
        if !self.registered.swap(true, Ordering::Relaxed) {
            self.register(world);
        }
        if self.defer_names.swap(false, Ordering::Relaxed) {
            let coords = *self
                .column
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(coords) = coords {
                init_names(world, coords);
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_data(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ELEVATOR_CONTACT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `ElevatorContactBlockEntity.write(..., clientPacket=true)` stops after
    /// `DoorControl` (server-only `Activate`/`ColumnTarget`/`ColumnActive` stay on disk).
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_data(&mut nbt, true);
        Some(nbt)
    }

    /// `invalidate`: the contact leaves its column.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let coords = *self
            .column
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(coords) = coords {
            remove_contact(world, coords, self.position.0.y);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// The contacts as blocks (`ElevatorContactBlock`, `RedstoneContactBlock`).
// ---------------------------------------------------------------------------

fn with_facing(block: &Block, state: BlockStateId, facing: BlockDirection) -> BlockStateId {
    set_props(block, state, &[("facing", direction_name(facing))])
}

/// Whether a contact connects redstone on its `direction` side, the way
/// the asking block is: not on the side it faces away from, its back.
fn connects_on(args: &EmitsRedstonePowerArgs<'_>, powered: bool) -> bool {
    powered
        && args.direction
            != facing_of(args.state.id).map_or(BlockDirection::Up, |facing| facing.opposite())
}

/// `ElevatorContactBlock`: a floor of an elevator's column.
pub struct ElevatorContactBlock;

impl BlockMetadata for ElevatorContactBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ELEVATOR_CONTACT])
    }
}

impl BlockBehaviour for ElevatorContactBlock {
    /// `DirectionalBlock.getStateForPlacement`: facing away from the player.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let away = args.player.get_entity().get_entity_facing_order()[0]
            .to_block_direction()
            .opposite();
        with_facing(args.block, args.block.default_state.id, away)
    }

    /// `neighborChanged`: a contact that redstone powers is called; one
    /// that loses the power is no longer called.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = flag(state, "powered");
        if powered == block_receives_redstone_power(args.world, args.position) {
            return;
        }
        let Some(next) = set_flag(args.block, state, "powered", !powered) else {
            return;
        };
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        if powered || flag(state, "calling") {
            return;
        }
        if let Some(coords) = column_coords_at(args.world, args.position) {
            call_to_contact(args.world, coords, state, args.block, args.position, true);
        }
    }

    /// `updateShape`: a contact face to face with another powers up.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if let Some(facing) = facing_of(args.state_id)
            && args.direction == facing
            && flag(args.state_id, "powering")
                != has_valid_contact(args.world, args.position, facing)
        {
            schedule_activation(args.world, args.position, args.block);
        }
        args.state_id
    }

    /// `tick`: the contact powers what is beside it while the cabin is at
    /// its floor, or another contact is face to face with it.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let was_powering = flag(state, "powering");
        let activated = with_contact(args.world, args.position, |contact| {
            contact.take_activation()
        })
        .unwrap_or(false);
        let facing_back = facing_of(state)
            .is_some_and(|facing| has_valid_contact(args.world, args.position, facing));
        let should_power = activated || facing_back;
        if (was_powering || should_power)
            && let Some(next) = set_flag(args.block, state, "powering", should_power)
        {
            args.world.set_block_state(
                args.position,
                next,
                BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_DROPS,
            );
        }
        args.world.update_neighbors(args.position, None);
    }

    /// `useItemOn`: the client opens the floor's screen; the wrench turns
    /// the contact, or turns it back into a redstone one.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::Success;
        }
        let turned = wrench::use_on(&args);
        if turned == BlockActionResult::SuccessServer
            && !args.player.get_entity().is_sneaking()
            && args.world.get_block(args.position) == args.block
        {
            swap_contact_kind(args.world, args.block, args.position);
        }
        turned
    }

    /// An empty hand opens the floor's screen too.
    fn normal_use(&self, _args: NormalUseArgs<'_>) -> BlockActionResult {
        BlockActionResult::Success
    }

    /// `canConnectRedstone` with `isSignalSource`.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        connects_on(&args, flag(args.state.id, "powering"))
    }

    /// `getSignal`: nothing to another contact, the signal to everyone else.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let to = args.position.offset(args.direction.opposite().to_offset());
        if args.world.get_block(&to) == args.block {
            return 0;
        }
        signal(flag(args.state.id, "powering"))
    }

    /// `shouldCheckWeakPower`.
    fn should_check_weak_power(&self, _state: &BlockState) -> bool {
        false
    }
}

/// `RedstoneContactBlock`: a contact that powers what is beside it while
/// face to face with another, and an elevator's floor before its column has
/// an elevator.
pub struct RedstoneContactBlock;

impl BlockMetadata for RedstoneContactBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[REDSTONE_CONTACT])
    }
}

impl BlockBehaviour for RedstoneContactBlock {
    /// `getStateForPlacement`: facing away from the player, or into the
    /// contact clicked on, and powered when that one faces back.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        // `getClickedFace().getOpposite()`: the registry hands the clicked
        // face's opposite to `on_place`.
        let into = args.direction;
        let facing = if args.player.get_entity().is_sneaking()
            || has_valid_contact(args.world, args.position, into)
        {
            into
        } else {
            args.player.get_entity().get_entity_facing_order()[0]
                .to_block_direction()
                .opposite()
        };
        let powered = has_valid_contact(args.world, args.position, facing);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("powered", bool_str(powered)),
            ],
        )
    }

    /// `RedstoneContactItem.getPlacementState`: a contact placed into a
    /// column an elevator runs on is one of the column's.
    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        swap_contact_kind(args.world, args.block, args.position);
    }

    /// `updateShape`: powered while the contact it faces faces back.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if let Some(facing) = facing_of(args.state_id)
            && args.direction == facing
        {
            let facing_back = has_valid_contact(args.world, args.position, facing);
            if flag(args.state_id, "powered") != facing_back {
                return set_flag(args.block, args.state_id, "powered", facing_back)
                    .unwrap_or(args.state_id);
            }
        }
        args.state_id
    }

    /// `onRemove`: a contact whose power changed tells its neighbours.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let now = args.world.get_block_state_id(args.position);
        if !args.moved
            && Block::from_state_id(args.old_state_id) == args.block
            && Block::from_state_id(now) == args.block
            && flag(args.old_state_id, "powered") != flag(now, "powered")
        {
            args.world.update_neighbors(args.position, None);
        }
    }

    /// `tick`: the power follows the contact it faces.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let Some(facing) = facing_of(state) else {
            return;
        };
        let facing_back = has_valid_contact(args.world, args.position, facing);
        if flag(state, "powered") != facing_back
            && let Some(next) = set_flag(args.block, state, "powered", facing_back)
        {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
    }

    /// `useItemOn`: the wrench turns the contact; turned into a column an
    /// elevator runs on, it becomes one of the column's.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let turned = wrench::use_on(&args);
        if turned == BlockActionResult::SuccessServer
            && !args.player.get_entity().is_sneaking()
            && args.world.get_block(args.position) == args.block
        {
            swap_contact_kind(args.world, args.block, args.position);
        }
        turned
    }

    /// `canConnectRedstone` with `isSignalSource`.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        connects_on(&args, flag(args.state.id, "powered"))
    }

    /// `getSignal`: 15 to every side but the one it faces.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let to_the_front =
            facing_of(args.state.id).is_some_and(|facing| args.direction == facing.opposite());
        if to_the_front {
            return 0;
        }
        signal(flag(args.state.id, "powered"))
    }

    /// `shouldCheckWeakPower`.
    fn should_check_weak_power(&self, _state: &BlockState) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// The pulley (`ElevatorPulleyBlock`, `ElevatorPulleyBlockEntity`).
// ---------------------------------------------------------------------------

/// `ElevatorPulleyBlock`.
pub struct ElevatorPulleyBlock;

impl BlockMetadata for ElevatorPulleyBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ELEVATOR_PULLEY])
    }
}

impl BlockBehaviour for ElevatorPulleyBlock {
    /// `HorizontalKineticBlock.getStateForPlacement`: facing the player.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction()
            .opposite();
        with_facing(args.block, args.block.default_state.id, facing)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: an empty hand starts or stops the elevator.
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if !args.player.may_build() || args.player.get_entity().is_sneaking() {
            return BlockActionResult::Fail;
        }
        let pulley = args
            .world
            .get_block_entity(args.position)
            .and_then(|entity| {
                entity
                    .as_any()
                    .downcast_ref::<ElevatorPulleyBlockEntity>()
                    .map(|pulley| pulley.clicked(args.world))
            });
        if pulley.is_none() {
            return BlockActionResult::Fail;
        }
        BlockActionResult::Success
    }
}

/// `ElevatorPulleyBlockEntity`: the cabin an elevator pulley hangs, by the
/// rope it has let out.
pub struct ElevatorPulleyBlockEntity {
    position: BlockPos,
    kinetic: Mutex<KineticData>,
    /// `offset`: the rope let out, in blocks; -1 once the cabin was put back.
    offset: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    /// `needsContraption`: the pulley waits for a cabin entity to hang.
    needs_contraption: AtomicBool,
    /// `forceMove`: the next packet places the clients' cabin outright.
    force_move: AtomicBool,
    waiting_for_speed_change: AtomicBool,
    arrived: AtomicBool,
    /// `clientOffsetTarget`: the target the clients last heard.
    client_offset_target: AtomicI32,
    /// `PulleyBlockEntity.initialOffset`.
    initial_offset: AtomicI32,
    prev_speed: Mutex<f32>,
    last_exception: Mutex<Option<String>>,
    contraption: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    sync_countdown: AtomicU32,
}

impl ElevatorPulleyBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            offset: Mutex::new(0.0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            needs_contraption: AtomicBool::new(true),
            force_move: AtomicBool::new(true),
            waiting_for_speed_change: AtomicBool::new(false),
            arrived: AtomicBool::new(true),
            client_offset_target: AtomicI32::new(0),
            initial_offset: AtomicI32::new(0),
            prev_speed: Mutex::new(0.0),
            last_exception: Mutex::new(None),
            contraption: Mutex::new(None),
            sync_countdown: AtomicU32::new(0),
        }
    }

    /// `read`. A running pulley waits for its cabin, an entity that is
    /// loaded with its chunk and finds the pulley again.
    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let pulley = Self::new(position);
        pulley
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        pulley
            .initial_offset
            .store(nbt.get_int("InitialOffset").unwrap_or(0), Ordering::Relaxed);
        pulley.needs_contraption.store(
            nbt.get_bool("NeedsContraption").unwrap_or(false),
            Ordering::Relaxed,
        );
        pulley
            .waiting_for_speed_change
            .store(nbt.get_bool("Waiting").unwrap_or(false), Ordering::Relaxed);
        *pulley
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("Offset").unwrap_or(0.0);
        *pulley
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        *pulley
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        pulley
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn speed(&self) -> f32 {
        self.lock_kinetic().speed
    }

    fn offset(&self) -> f32 {
        *self
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_offset(&self, offset: f32) {
        *self
            .offset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = offset;
    }

    fn contraption(&self) -> Option<Arc<ControlledContraptionEntity>> {
        self.contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The cabin and what the pulley knows of it.
    fn cabin(&self) -> Option<(Arc<ControlledContraptionEntity>, ElevatorData)> {
        let contraption = self.contraption()?;
        let elevator = contraption.elevator()?;
        Some((contraption, elevator))
    }

    pub(super) fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// `LinearActuatorBlockEntity.isAttachedTo`.
    fn holds(&self, contraption: &ControlledContraptionEntity) -> bool {
        self.contraption()
            .is_some_and(|held| std::ptr::eq(Arc::as_ptr(&held), std::ptr::from_ref(contraption)))
    }

    /// `attach`: a cabin that found its pulley again, one loaded with its
    /// chunk, hangs from here on, back on its rope, and its column is this
    /// elevator's again.
    fn attach(&self, world: &Arc<World>, contraption: &Arc<ControlledContraptionEntity>) {
        let Some(elevator) = contraption.elevator() else {
            return;
        };
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(contraption));
        self.running.store(true, Ordering::Relaxed);
        if self.offset() >= 0.0 {
            self.reset_contraption_to_offset();
        }
        set_active(world, elevator.column, true);
        self.tell(world);
    }

    /// `PulleyBlockEntity.toPosition`: where the cabin hangs with `offset`
    /// rope out.
    fn to_position(offset: f32, elevator: &ElevatorData) -> Vector3<f64> {
        Vector3::new(
            f64::from(elevator.anchor.0.x),
            f64::from(elevator.anchor.0.y) + f64::from(elevator.initial_offset) - f64::from(offset),
            f64::from(elevator.anchor.0.z),
        )
    }

    /// `LinearActuatorBlockEntity.getExtensionRange`, a pulley's: down to
    /// the bottom of the world.
    fn extension_range(&self, world: &Arc<World>) -> i32 {
        (self.position.0.y - 1 - world.get_bottom_y()).clamp(0, MAX_ROPE_LENGTH)
    }

    /// `getGridOffset`.
    fn grid_offset(&self, world: &Arc<World>, offset: f32) -> i32 {
        ((offset + 0.5) as i32).clamp(0, self.extension_range(world))
    }

    /// `ElevatorPulleyBlockEntity.getTargetOffset`.
    fn target_offset(&self, world: &Arc<World>) -> i32 {
        self.cabin()
            .and_then(|(_, elevator)| {
                current_target_y(world, &elevator)
                    .map(|target| self.position.0.y - target + elevator.contact_y_offset - 1)
            })
            .unwrap_or_else(|| self.offset() as i32)
    }

    /// `ElevatorPulleyBlockEntity.getMovementSpeed`: towards the floor
    /// called, within what the pulley's speed allows and a stop at the
    /// floor needs.
    fn movement_speed(&self, world: &Arc<World>) -> f32 {
        let current_target = self.target_offset(world);
        if current_target != self.client_offset_target.load(Ordering::Relaxed) {
            self.client_offset_target
                .store(current_target, Ordering::Relaxed);
            self.tell(world);
        }
        let diff = current_target as f32 - self.offset();
        let limit = (self.speed() * 2.0 * BLOCKS_PER_RPM).clamp(-MAX_CABIN_SPEED, MAX_CABIN_SPEED);
        let rpm_limit = limit.abs();
        let acceleration = 0.0075 + rpm_limit * (0.0175 - 0.0075);
        let deceleration = (2.0 * diff.abs() * acceleration).sqrt();
        let previous = *self
            .prev_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let speed = approach(diff, rpm_limit, previous, acceleration, deceleration);
        self.arrived.store(diff.abs() < 0.5, Ordering::Relaxed);
        *self
            .prev_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = speed;
        speed
    }

    /// `LinearActuatorBlockEntity.resetContraptionToOffset`.
    fn reset_contraption_to_offset(&self) {
        if let Some((contraption, elevator)) = self.cabin() {
            contraption.set_position(Self::to_position(self.offset(), &elevator));
        }
    }

    /// `clicked`: a click stops a running elevator, or starts one.
    fn clicked(&self, world: &Arc<World>) {
        if self.is_running() {
            self.disassemble(world);
        } else {
            self.assemble_next_tick.store(true, Ordering::Relaxed);
        }
    }

    /// `LinearActuatorBlockEntity.tryDisassemble`, with `MOVE_NEVER_PLACE`:
    /// the cabin waits where it is.
    fn try_disassemble(&self) {
        self.waiting_for_speed_change.store(true, Ordering::Relaxed);
    }

    /// `ElevatorPulleyBlockEntity.assemble`: takes the cabin below the rope
    /// into an entity, and the contacts of its column as the floors it may
    /// reach.
    fn assemble(&self, world: &Arc<World>) -> Result<(), String> {
        if world.get_block(&self.position).name != ELEVATOR_PULLEY || self.speed() == 0.0 {
            return Ok(());
        }
        // The rope runs down to the first block in its way.
        let mut length = 1;
        while length <= MAX_ROPE_LENGTH {
            let state = world.get_block_state(&self.position.down_height(length));
            if state.get_block_collision_shapes().next().is_some() && !state.replaceable() {
                break;
            }
            length += 1;
        }
        let offset = length - 1;
        self.force_move.store(true, Ordering::Relaxed);
        self.needs_contraption.store(false, Ordering::Relaxed);
        let anchor = self.position.down_height(offset + 1);
        self.set_offset(0.0);
        let kind = ContraptionKind::Elevator {
            initial_offset: offset,
            column: ColumnCoords {
                x: 0,
                z: 0,
                side: BlockDirection::Up,
            },
            contact_y_offset: 0,
            max_contact_y: 0,
            min_contact_y: 0,
        };
        let gathered = gather::search(world, anchor.0, self.position.0)?;
        let contraption = match gathered {
            // `ElevatorContraption.assemble`: nothing gathered is nothing
            // to hang.
            None => None,
            Some(gathered) => ControlledContraptionEntity::assemble_kind(
                world,
                self.position,
                anchor,
                BlockDirection::Down,
                &gathered,
                0,
                kind,
            )?,
        };
        let Some(contraption) = contraption else {
            // Nothing to hang: a pulley turning downwards runs empty, one
            // turning upwards waits for a cabin.
            if self.speed() > 0.0 {
                return Ok(());
            }
            self.running.store(true, Ordering::Relaxed);
            self.tell(world);
            return Ok(());
        };
        let Some(elevator) = contraption.elevator() else {
            return Ok(());
        };
        self.set_offset(offset as f32);
        let highest = self.position.0.y + elevator.contact_y_offset - 1;
        contraption.set_elevator_reach(highest, highest - MAX_ROPE_LENGTH);
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&contraption));
        self.needs_contraption.store(true, Ordering::Relaxed);
        // The column starts with the cabin's own floor called.
        let called = self.position.0.y + elevator.contact_y_offset - 1 - offset;
        target(world, elevator.column, called);
        gather_all(world, elevator.column);
        set_active(world, elevator.column, true);
        let floor = with_contact(world, &elevator.column.contact_at(called), |contact| {
            contact.names().0
        })
        .unwrap_or_default();
        floor_reached(world, elevator.column, &floor);
        self.client_offset_target.store(called, Ordering::Relaxed);
        self.arrived.store(true, Ordering::Relaxed);
        self.running.store(true, Ordering::Relaxed);
        self.tell(world);
        Ok(())
    }

    /// `ElevatorPulleyBlockEntity.disassemble` over `PulleyBlockEntity.disassemble`:
    /// the cabin is put back where it hangs; the elevator leaves no rope.
    fn disassemble(&self, world: &Arc<World>) {
        if let Some((_, elevator)) = self.cabin() {
            set_active(world, elevator.column, false);
        }
        if self.is_running() || self.contraption().is_some() {
            let offset = self.grid_offset(world, self.offset());
            self.set_offset(offset as f32);
            self.reset_contraption_to_offset();
            let contraption = self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(contraption) = contraption {
                contraption.disassemble(world);
            }
            self.initial_offset.store(0, Ordering::Relaxed);
            self.running.store(false, Ordering::Relaxed);
        }
        self.set_offset(-1.0);
        self.tell(world);
    }

    /// `LinearActuatorBlockEntity.tick`: the rope follows the speed towards
    /// the floor called, and a cabin that left the world is forgotten.
    fn tick_actuator(&self, world: &Arc<World>) {
        if self
            .contraption()
            .is_some_and(|contraption| contraption.get_entity().is_removed())
        {
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        if self.waiting_for_speed_change.load(Ordering::Relaxed) {
            return;
        }
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            if self.is_running() {
                if self.speed() == 0.0 {
                    self.try_disassemble();
                } else {
                    self.tell(world);
                }
            } else if self.speed() != 0.0 {
                let assembled = self.assemble(world);
                *self
                    .last_exception
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = assembled.err();
                self.tell(world);
            }
            return;
        }
        if !self.is_running() {
            return;
        }
        let cabin = self.cabin();
        let present = cabin.is_some();
        let stalled = cabin
            .as_ref()
            .is_some_and(|(contraption, _)| contraption.is_stalled());
        if self.needs_contraption.load(Ordering::Relaxed) && !present {
            return;
        }
        let movement_speed = self.movement_speed(world);
        let new_offset = self.offset() + movement_speed;
        // `moveAndCollideContraption`. The speed is read once more for the
        // cabin's travel and once for its motion, and every reading steps the
        // elevator's previous speed: the client runs this too for its own
        // cabin, which ran ahead of the server's while they accelerated.
        if let Some((contraption, _)) = &cabin
            && !stalled
        {
            let travel = self.movement_speed(world);
            let motion = self.movement_speed(world);
            contraption.set_contraption_motion(Vector3::new(0.0, -f64::from(motion), 0.0));
            let position = contraption.position();
            contraption.set_position(position.add(&Vector3::new(0.0, -f64::from(travel), 0.0)));
        }
        if !present || !stalled {
            self.set_offset(new_offset);
        }
        let offset = self.offset();
        let range = self.extension_range(world) as f32;
        if offset <= 0.0 || offset >= range {
            self.set_offset(if offset <= 0.0 { 0.0 } else { range });
            self.reset_contraption_to_offset();
            self.try_disassemble();
            if self.waiting_for_speed_change.load(Ordering::Relaxed) {
                self.force_move.store(true, Ordering::Relaxed);
                self.tell(world);
            }
        }
    }

    /// `ElevatorPulleyBlockEntity.triggerContact`: the floor contact at the
    /// cabin's contact's height powers what is beside it.
    fn trigger_contact(world: &Arc<World>, coords: ColumnCoords, y: i32) {
        let pos = coords.contact_at(y);
        if !world.level.is_chunk_loaded(&pos.chunk_position()) {
            return;
        }
        let (block, state) = world.get_block_and_state(&pos);
        if block.name != ELEVATOR_CONTACT || flag(state.id, "powering") {
            return;
        }
        with_contact(world, &pos, |contact| {
            contact.activate.store(true, Ordering::Relaxed);
            contact.mark_disk_dirty(world);
        });
        schedule_activation(world, &pos, block);
    }

    /// `ElevatorPulleyBlockEntity.lazyTick`: while the cabin is at its
    /// floor, the floor's contact keeps powering what is beside it.
    fn lazy_tick(&self, world: &Arc<World>) {
        self.tell(world);
        let Some((contraption, elevator)) = self.cabin() else {
            return;
        };
        if self.arrived.load(Ordering::Relaxed) && self.target_offset(world) == self.offset() as i32
        {
            let level = (0.5 + contraption.position().y).floor() as i32;
            Self::trigger_contact(world, elevator.column, level + elevator.contact_y_offset);
        }
    }

    /// `onStall`: the clients see the cabin put back to the rope's offset.
    pub(super) fn on_stall(&self, world: &Arc<World>) {
        self.force_move.store(true, Ordering::Relaxed);
        self.tell(world);
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

/// `getMovementSpeed`'s clamps: towards `diff` within `limit`, changing from
/// `previous` by at most `acceleration`, and by at most what a stop from
/// here needs (`deceleration`).
fn approach(diff: f32, limit: f32, previous: f32, acceleration: f32, deceleration: f32) -> f32 {
    diff.clamp(-limit, limit)
        .clamp(previous - acceleration, previous + acceleration)
        .clamp(-deceleration, deceleration)
}

/// `LinearActuatorBlockEntity.isAttachedTo`'s question for a pulley.
pub(super) fn holds(entity: &dyn BlockEntity, contraption: &ControlledContraptionEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<ElevatorPulleyBlockEntity>()
        .is_some_and(|pulley| pulley.holds(contraption))
}

/// `IControlContraption`: an elevator pulley.
pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<ElevatorPulleyBlockEntity>()
        .is_some()
}

/// `IControlContraption.attach` for a pulley's block entity.
pub(super) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<ControlledContraptionEntity>,
) {
    if let Some(pulley) = entity.as_any().downcast_ref::<ElevatorPulleyBlockEntity>() {
        pulley.attach(world, contraption);
    }
}

impl KineticEntity for ElevatorPulleyBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `onSpeedChanged`: the elevator starts by a click only.
    fn speed_changed(&self, _world: &Arc<World>, _previous: f32) {}
}

impl BlockEntity for ElevatorPulleyBlockEntity {
    /// `KineticBlockEntity.tick`, `LinearActuatorBlockEntity.tick` and
    /// `ElevatorPulleyBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let was_arrived = self.arrived.load(Ordering::Relaxed);
        self.tick_actuator(world);
        let Some((contraption, elevator)) = self.cabin() else {
            return;
        };
        self.waiting_for_speed_change
            .store(false, Ordering::Relaxed);
        contraption.set_arrived(was_arrived);
        // `SmartBlockEntity.tick` -> `lazyTick` runs every 3 ticks whether
        // moving or arrived so clients stay synced and chunks stay dirty.
        if self.sync_countdown.fetch_add(1, Ordering::Relaxed) >= SYNC_TICKS - 1 {
            self.sync_countdown.store(0, Ordering::Relaxed);
            self.lazy_tick(world);
        }
        if !self.arrived.load(Ordering::Relaxed) {
            return;
        }
        let y = contraption.position().y;
        let target_level = current_target_y(world, &elevator)
            .unwrap_or_else(|| (0.5 + y).floor() as i32 + elevator.contact_y_offset);
        if !was_arrived {
            Self::trigger_contact(world, elevator.column, target_level);
            // `ContactMovementBehaviour.visitNewPosition` at an elevator
            // contact: every contact of the column shows this floor as the
            // one the cabin is at.
            let floor = with_contact(
                world,
                &elevator.column.contact_at(target_level),
                |contact| contact.names().0,
            )
            .unwrap_or_default();
            floor_reached(world, elevator.column, &floor);
            play_named_sound(
                world,
                "create:contraption_disassemble",
                SoundCategory::Blocks,
                &self.position.down_height(self.offset() as i32).0.to_f64(),
                0.75,
                0.8,
                None,
            );
        }
        // `setPos`: a quarter of the way to the exact floor.
        let mut diff = f64::from(target_level) - y - f64::from(elevator.contact_y_offset);
        if diff.abs() > 0.0078125 {
            diff *= 0.25;
        }
        let position = contraption.position();
        contraption.set_position(position.add(&Vector3::new(0.0, diff, 0.0)));
    }

    /// `write`: the linear actuator's, the pulley's and the kinetics' NBT.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("InitialOffset", self.initial_offset.load(Ordering::Relaxed));
        nbt.put_bool("Running", self.is_running());
        nbt.put_bool(
            "Waiting",
            self.waiting_for_speed_change.load(Ordering::Relaxed),
        );
        nbt.put_float("Offset", self.offset());
        let exc = self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        super::write_assembly_exception(nbt, exc.as_deref());
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ELEVATOR_PULLEY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// The clients hear the same, and the floor called and a forced move.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        nbt.put_int(
            "ClientTarget",
            self.client_offset_target.load(Ordering::Relaxed),
        );
        if self.force_move.swap(false, Ordering::Relaxed) {
            nbt.put_bool("ForceMovement", true);
        }
        Some(nbt)
    }

    /// `remove`: a pulley taken away puts its cabin back.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disassemble(world);
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// The elevator's packets.
// ---------------------------------------------------------------------------

/// A `VarInt` read off the front of `rest`, which moves past it.
fn var_int(rest: &mut &[u8]) -> Option<i32> {
    Some(VarInt::decode(rest).ok()?.0)
}

/// `ByteBufCodecs.stringUtf8(max_chars)`: a UTF-8 string of at most that
/// many characters, read off the front of `rest`.
fn utf8(rest: &mut &[u8], max_chars: usize) -> Option<String> {
    let length = usize::try_from(var_int(rest)?).ok()?;
    let bytes = rest.get(..length)?;
    *rest = &rest[length..];
    let text = std::str::from_utf8(bytes).ok()?;
    (text.chars().count() <= max_chars).then(|| text.to_owned())
}

/// A custom payload to one player who has the channel.
fn send(player: &Player, channel: &'static str, body: &[u8]) {
    let packet = CCustomPayload::new(channel, body);
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(channel)
        && let Ok(bytes) = client.serialize_packet(&packet)
    {
        client.try_enqueue_packet(bytes);
    }
}

/// The contraption entity an elevator packet names, by the `INT` at the
/// start of `data`.
fn with_contraption<R>(
    world: &Arc<World>,
    data: &[u8],
    with: impl FnOnce(&ControlledContraptionEntity) -> R,
) -> Option<R> {
    let id = data
        .get(..4)
        .and_then(|bytes| Some(i32::from_be_bytes(bytes.try_into().ok()?)))?;
    world
        .get_entity_by_id(id)?
        .cast_any()
        .downcast_ref::<ControlledContraptionEntity>()
        .map(with)
}

/// `ElevatorContactEditPacket.handle` (`create:configure_elevator_contact`):
/// the player named the floor of the contact at the position.
pub(crate) fn configure_contact(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_block_pos(data, 0) else {
        return;
    };
    let Some(rest) = data.get(8..) else {
        return;
    };
    let mut rest = rest;
    let (Some(short_name), Some(long_name)) = (
        utf8(&mut rest, SHORT_NAME_CHARS),
        utf8(&mut rest, LONG_NAME_CHARS),
    ) else {
        return;
    };
    let Some(door) = var_int(&mut rest) else {
        return;
    };
    if player.is_spectator() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position())
        || !world.block_within_reach(player, &position, CONFIGURE_RANGE)
    {
        return;
    }
    with_contact(&world, &position, |contact| {
        contact.configured(&world, short_name, long_name, door);
    });
}

/// `ElevatorFloorListPacket.RequestFloorList.handle`
/// (`create:request_floor_list`): the cabin's floors, for its controls.
pub(crate) fn request_floors(player: &Arc<Player>, data: &[u8]) {
    let world = player.world();
    let Some((id, column)) = with_contraption(&world, data, |contraption| {
        contraption
            .elevator()
            .map(|elevator| (contraption.id(), elevator.column))
    })
    .flatten() else {
        return;
    };
    let list = names_list(&world, column);
    let mut body = Vec::new();
    let listed = body.write_i32(id).is_ok()
        && body.write_var_int(&VarInt(list.len() as i32)).is_ok()
        && list
            .iter()
            .try_for_each(|(y, short, long)| {
                body.write_i32(*y)
                    .and_then(|()| body.write_string(short))
                    .and_then(|()| body.write_string(long))
            })
            .is_ok();
    if listed {
        send(player, UPDATE_ELEVATOR_FLOORS, &body);
    }
}

/// `ElevatorTargetFloorPacket.handle` (`create:elevator_set_floor`): the
/// player picked a floor on the cabin's controls.
pub(crate) fn set_floor(player: &Arc<Player>, data: &[u8]) {
    let world = player.world();
    let Some((cabin, column, reach)) = with_contraption(&world, data, |contraption| {
        contraption.elevator().map(|elevator| {
            (
                contraption.position(),
                elevator.column,
                elevator.min_contact_y..=elevator.max_contact_y,
            )
        })
    })
    .flatten() else {
        return;
    };
    let Some(target) = data
        .get(4..8)
        .and_then(|bytes| Some(i32::from_be_bytes(bytes.try_into().ok()?)))
    else {
        return;
    };
    let player_at = player.get_entity().pos.load();
    if cabin.squared_distance_to_vec(&player_at) > FLOOR_SELECTION_RANGE_SQUARED {
        return;
    }
    if !floors(&world, column).contains(&target) || !reach.contains(&target) {
        return;
    }
    let pos = column.contact_at(target);
    let (block, state) = world.get_block_and_state(&pos);
    if block.name == ELEVATOR_CONTACT {
        call_to_contact(&world, column, state.id, block, &pos, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floors_without_names_are_numbered_between_the_named_ones() {
        // Unnamed floors end one below the next numbered one and are
        // counted on from; a numbered floor too close below the one before
        // it is counted on too, and so keeps past its own number.
        let names = ["", "", "5", "", "", ""].map(str::to_owned);
        assert_eq!(
            numbered(&names),
            vec![
                Some("4".to_owned()),
                Some("5".to_owned()),
                Some("6".to_owned()),
                Some("7".to_owned()),
                Some("8".to_owned()),
                Some("9".to_owned()),
            ]
        );
        let close = ["3".to_owned(), "2".to_owned(), String::new()];
        assert_eq!(
            numbered(&close),
            vec![None, Some("4".to_owned()), Some("5".to_owned())]
        );
        // A name that is not a number keeps out of the numbering.
        let named = ["lobby".to_owned(), String::new()];
        assert_eq!(numbered(&named), vec![None, Some("0".to_owned())]);
    }

    #[test]
    fn a_cabin_eases_into_its_floor() {
        // Far from the floor the speed is the pulley's, changing by at most
        // the acceleration; near it, no more than a stop needs.
        assert_eq!(approach(10.0, 0.5, 0.375, 0.015625, 0.59375), 0.390625);
        assert_eq!(
            approach(0.015625, 0.5, 0.09375, 0.015625, 0.0234375),
            0.0234375
        );
        assert_eq!(approach(-10.0, 0.5, 0.0, 0.0078125, 0.59375), -0.0078125);
    }

    #[test]
    fn elevator_contact_saves_door_control_as_string_and_splits_client_nbt() {
        let mut nbt = NbtCompound::new();
        nbt.put_string("ShortName", "1F".to_owned());
        nbt.put_string("LongName", "Lobby".to_owned());
        nbt.put_string("DoorControl", "EAST".to_owned());
        nbt.put_bool("Activate", true);
        nbt.put_int("ColumnTarget", 72);
        nbt.put_bool("ColumnActive", true);

        let contact = ElevatorContactBlockEntity::read(&nbt, BlockPos::new(0, 64, 0));
        assert_eq!(contact.door_control.load(Ordering::Relaxed), 2);
        assert!(contact.column_called.load(Ordering::Relaxed));
        assert_eq!(contact.column_target.load(Ordering::Relaxed), 72);
        assert!(contact.column_active.load(Ordering::Relaxed));

        let mut disk = NbtCompound::new();
        contact.write_nbt(&mut disk);
        assert_eq!(disk.get_string("DoorControl"), Some("EAST"));
        assert_eq!(disk.get_int("ColumnTarget"), Some(72));
        assert_eq!(disk.get_bool("ColumnActive"), Some(true));
        assert_eq!(disk.get_bool("Activate"), Some(true));

        let client = contact.chunk_data_nbt().unwrap();
        assert_eq!(client.get_string("DoorControl"), Some("EAST"));
        assert!(client.get("Activate").is_none());
        assert!(client.get("ColumnTarget").is_none());
        assert!(client.get("ColumnActive").is_none());

        // Legacy Pumpkin Int DoorControl still reads cleanly.
        let mut legacy = NbtCompound::new();
        legacy.put_int("DoorControl", 5);
        let from_legacy = ElevatorContactBlockEntity::read(&legacy, BlockPos::new(0, 64, 0));
        assert_eq!(from_legacy.door_control.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn elevator_pulley_disk_nbt_matches_java_create() {
        let mut nbt = NbtCompound::new();
        nbt.put_bool("Running", true);
        nbt.put_float("Offset", 4.5);
        nbt.put_int("InitialOffset", 0);
        super::super::write_assembly_exception(&mut nbt, Some("too many blocks"));

        let pulley = ElevatorPulleyBlockEntity::read(&nbt, BlockPos::new(0, 80, 0));
        let mut disk = NbtCompound::new();
        pulley.write_nbt(&mut disk);
        assert_eq!(disk.get_bool("Running"), Some(true));
        assert_eq!(disk.get_float("Offset"), Some(4.5));
        assert!(disk.get("ScrollValue").is_none());
        assert!(disk.get("NeedsContraption").is_none());
        assert_eq!(
            super::super::read_assembly_exception(&disk).as_deref(),
            Some("too many blocks")
        );
    }
}
