//! Simulated's auger shafts: screws that carry stacks of items along a line.
//!
//! An auger takes a stack from the inventory behind it and hands it on down
//! its line at the speed it turns; an auger cogwheel is one with a small
//! cogwheel around it.
//!
//! Ported from `S:content.blocks.auger_shaft` (Create: Aeronautics' Simulated,
//! MIT licensed) on Create's `RotatedPillarKineticBlock` and
//! `KineticBlockEntity`. `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::Taggable;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetStateForNeighborUpdateArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::kinetics::blocks::{
    PLACEMENT_ASSIST_RANGE, axis_name, count_down, ordered_by_distance, place_by_helper,
};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::logistics::inventory::{
    self, ExtractionCountMode, Handler, ItemHandler, extract_from_slot, insert_into_slot,
};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::server::Server;
use crate::world::World;

/// The augers' block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:auger_shaft";

const SHAFT: &str = "simulated:auger_shaft";
const COG: &str = "simulated:auger_cog";
/// `AllBlocks.INDUSTRIAL_IRON_BLOCK`.
const INDUSTRIAL_IRON: &str = "create:industrial_iron_block";

/// `AugerShaftBlockEntity.MAX_AUGER_SPEED_TICKS`: the ticks a stack takes to
/// cross an auger at 256 RPM.
const MAX_AUGER_SPEED_TICKS: f32 = 8.0;
/// `SimStress.setImpact(0.5)`.
const STRESS_IMPACT: f32 = 0.5;
/// `AugerInventory`: `SingleSlotContainer(64)`.
const SLOT_LIMIT: u8 = 64;
/// `AugerActorInventory`: `MultiSlotContainer(8)`, for what a harvester
/// beside the auger gives it.
const ACTOR_SLOTS: usize = 8;
/// `extract`: what an auger takes of the inventory behind it at a time.
const EXTRACT_AMOUNT: u8 = 16;
/// `Mth.equal`.
const EPSILON: f32 = 1.0e-5;

/// Whether `name` is one of the two augers.
pub(crate) fn is_auger(name: &str) -> bool {
    matches!(name, SHAFT | COG)
}

/// The way an auger's axis lies: its positive and its negative direction.
fn axis_ends(state: BlockStateId) -> Option<(BlockDirection, BlockDirection)> {
    Some(match mods::state_prop(state, "axis")? {
        "x" => (BlockDirection::East, BlockDirection::West),
        "y" => (BlockDirection::Up, BlockDirection::Down),
        _ => (BlockDirection::South, BlockDirection::North),
    })
}

/// `AugerShaftBlock.connects`: the auger at `position` lies the same way.
fn connects(world: &World, position: &BlockPos, axis_state: BlockStateId) -> bool {
    let (block, state) = world.get_block_and_state(position);
    is_auger(block.name)
        && mods::state_prop(state.id, "axis") == mods::state_prop(axis_state, "axis")
        && mods::state_prop(state.id, "axis").is_some()
}

/// The `section` and the six side flags of an auger whose neighbours are as
/// they are: `AugerShaftBlock.updateShape`.
fn update_shape(
    world: &World,
    state: BlockStateId,
    position: &BlockPos,
    dir: BlockDirection,
) -> BlockStateId {
    let Some((positive, negative)) = axis_ends(state) else {
        return state;
    };
    let at_positive = connects(world, &position.offset(positive.to_offset()), state);
    let at_negative = connects(world, &position.offset(negative.to_offset()), state);
    let section = match (at_positive, at_negative) {
        (true, false) => "end",
        (false, true) => "front",
        (true, true) => "middle",
        (false, false) => "single",
    };
    let neighbour = world.get_block_state_id(&position.offset(dir.to_offset()));
    let neighbour_block = Block::from_state_id(neighbour).name;
    let funnel = crate::mods::create::logistics::funnel::funnel_facing(neighbour) == Some(dir);
    let chute = dir.to_axis() == pumpkin_data::block_properties::Axis::Y
        && matches!(neighbour_block, "create:chute" | "create:smart_chute");
    let flag = if funnel || chute { "true" } else { "false" };
    let side = match dir {
        BlockDirection::North => "north",
        BlockDirection::East => "east",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
    };
    mods::state_with(
        Block::from_state_id(state),
        &mods::state_props(state)
            .iter()
            .map(|(key, value)| {
                (
                    *key,
                    match *key {
                        "section" => section,
                        other if other == side => flag,
                        _ => *value,
                    },
                )
            })
            .collect::<Vec<_>>(),
    )
    .map_or(state, |next| next.id)
}

/// What the auger remembers: the stack it carries, what a harvester gave
/// it, how far the stack has come, and whether the wrench is changing it.
#[derive(Clone)]
struct AugerData {
    item: ItemStack,
    actors: Vec<ItemStack>,
    /// `MultiSlotContainer.storedItemCount`.
    stored_count: i32,
    /// `updateTracker`: the stack's way across the auger, and where it was
    /// a tick ago.
    progress: f32,
    previous: f32,
    /// `beingWrenched`.
    wrenched: bool,
}

impl Default for AugerData {
    fn default() -> Self {
        Self {
            item: ItemStack::EMPTY.clone(),
            actors: vec![ItemStack::EMPTY.clone(); ACTOR_SLOTS],
            stored_count: 0,
            progress: 0.0,
            previous: 0.0,
            wrenched: false,
        }
    }
}

/// `AugerShaftBlockEntity.getItemSpeed`: the share of the auger a stack
/// crosses in a tick at `speed` RPM.
fn item_speed(speed: f32) -> f32 {
    let total_ticks = MAX_AUGER_SPEED_TICKS / (speed.abs() / 256.0);
    1.0 / total_ticks
}

/// `ContainerSlot.insertStack` into the auger's slot: up to 64, or the
/// item's own stack size, onto an empty slot or the same item.
fn insert_into_auger(item: &mut ItemStack, stack: &ItemStack) -> usize {
    let same = item.is_empty() || item.item.id == stack.item.id;
    if !same || stack.is_empty() {
        return 0;
    }
    let limit = SLOT_LIMIT.min(stack.get_max_stack_size());
    let inserted =
        usize::from(limit.saturating_sub(item.item_count)).min(usize::from(stack.item_count));
    if inserted > 0 {
        if item.is_empty() {
            *item = stack.copy_with_count(u8::try_from(inserted).unwrap_or(0));
        } else {
            item.increment(u8::try_from(inserted).unwrap_or(0));
        }
    }
    inserted
}

/// Simulated's `AugerShaftBlockEntity`.
pub struct AugerShaftBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<AugerData>,
    /// `setChanged` through the item handler: the clients hear of it at the
    /// next tick.
    changed: std::sync::atomic::AtomicBool,
}

impl AugerShaftBlockEntity {
    /// A fresh auger at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(AugerData::default()),
            changed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The auger behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AugerData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The auger at `position`.
    fn at(world: &World, position: &BlockPos) -> Option<Arc<Self>> {
        inventory::downcast_block_entity(&world.get_block_entity(position)?)
    }

    /// `SimInventoryService`'s inventory of an auger: its slot, to a side;
    /// a cogwheel auger has none to give.
    pub fn item_handler(self: &Arc<Self>, world: &World) -> Option<Handler> {
        if Block::from_state_id(world.get_block_state_id(&self.position)).name == COG {
            return None;
        }
        Some(self.clone())
    }

    /// What a harvester beside the auger gives it: the deposit goes into the
    /// auger's eight actor slots; what did not fit goes back.
    pub fn receive_item(self: &Arc<Self>, world: &Arc<World>, stack: &ItemStack) -> ItemStack {
        if crate::mods::create::kinetics::cell_speed(&self.kinetic) == 0.0 {
            return stack.clone();
        }
        let mut left = stack.clone();
        let mut data = self.lock();
        for slot in &mut data.actors {
            if left.is_empty() {
                break;
            }
            if slot.is_empty() || slot.item.id == left.item.id {
                let taken = insert_into_auger(slot, &left);
                left.decrement(u8::try_from(taken).unwrap_or(0));
            }
        }
        data.stored_count = data
            .actors
            .iter()
            .map(|slot| i32::from(slot.item_count))
            .sum();
        drop(data);
        self.sync(world);
        left
    }

    /// `handleUpdateTracking`: a turning auger takes a stack from behind it
    /// when it carries none, and carries what it has across itself in the
    /// time its speed gives; at the far end it hands it to the auger there.
    fn transport(&self, world: &Arc<World>) {
        // The kinetic pass takes the auger's data after its kinetic cell.
        let speed = crate::mods::create::kinetics::cell_speed(&self.kinetic);
        let state = world.get_block_state_id(&self.position);
        let mut data = self.lock();
        if speed == 0.0 {
            data.progress = 0.0;
            data.previous = 0.0;
            return;
        }
        let Some((positive, negative)) = axis_ends(state) else {
            return;
        };
        let flow = if speed > 0.0 { positive } else { negative };
        if data.item.is_empty() {
            self.extract(world, &mut data, flow);
            if data.item.is_empty() {
                data.progress = 0.0;
                data.previous = 0.0;
                return;
            }
        }
        // `LerpedFloat` chasing 1 the linear way.
        let step = item_speed(speed);
        data.previous = data.progress;
        data.progress += (1.0 - data.progress).clamp(-step, step);
        if (data.previous - data.progress).abs() >= EPSILON
            || (data.progress - 1.0).abs() >= EPSILON
        {
            return;
        }
        // `handleItemPassed`.
        let ahead = self.position.offset(flow.to_offset());
        let mut moved = 0;
        if let Some(auger) = Self::at(world, &ahead) {
            let mut other = auger.lock();
            moved = insert_into_auger(&mut other.item, &data.item);
            if moved > 0 {
                data.item.decrement(u8::try_from(moved).unwrap_or(0));
            }
        }
        data.progress = 0.0;
        data.previous = 0.0;
        if moved > 0 {
            drop(data);
            self.sync(world);
        }
    }

    /// `extract`: what a harvester gave the auger, or else what the
    /// inventory behind it gives.
    fn extract(&self, world: &Arc<World>, data: &mut AugerData, flow: BlockDirection) {
        if let Some(largest) = data
            .actors
            .iter()
            .enumerate()
            .filter(|(_, slot)| !slot.is_empty())
            .max_by_key(|(_, slot)| slot.item_count)
            .map(|(index, _)| index)
        {
            let taken = std::mem::replace(&mut data.actors[largest], ItemStack::EMPTY.clone());
            insert_into_auger(&mut data.item, &taken);
            data.stored_count = data
                .actors
                .iter()
                .map(|slot| i32::from(slot.item_count))
                .sum();
        }
        if !data.item.is_empty() {
            return;
        }
        let behind = self.position.offset(flow.opposite().to_offset());
        if is_auger(Block::from_state_id(world.get_block_state_id(&behind)).name) {
            return;
        }
        let Some(handler) = inventory::handler_at(world, &behind) else {
            return;
        };
        let extracted = inventory::extract(
            handler.as_ref(),
            |_| true,
            ExtractionCountMode::UpTo,
            EXTRACT_AMOUNT,
            false,
        );
        if !extracted.is_empty() {
            insert_into_auger(&mut data.item, &extracted);
        }
    }

    /// `notifyUpdate`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `write`, `clientPacket` aside.
    fn write(&self, nbt: &mut NbtCompound, client_packet: bool) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        let data = self.lock();
        let mut slot = NbtCompound::new();
        slot.put_int("index", 0);
        if !data.item.is_empty() {
            let mut item = NbtCompound::new();
            data.item.write_item_stack(&mut item);
            slot.put_compound("item", item);
        }
        nbt.put_compound("Inventory", slot);
        let mut actors = NbtCompound::new();
        actors.put_int("Stored Count", data.stored_count);
        let mut items = Vec::new();
        for (index, stack) in data.actors.iter().enumerate() {
            let mut item = NbtCompound::new();
            item.put_int("index", index as i32);
            if !stack.is_empty() {
                let mut stack_nbt = NbtCompound::new();
                stack.write_item_stack(&mut stack_nbt);
                item.put_compound("item", stack_nbt);
            }
            items.push(NbtTag::Compound(item));
        }
        actors.put_list("Items", items);
        nbt.put_compound("ActorInventory", actors);
        if !client_packet {
            nbt.put_float("Progress", data.progress);
        }
    }
}

impl ItemHandler for AugerShaftBlockEntity {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        debug_assert_eq!(slot, 0);
        self.lock().item.clone()
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        debug_assert_eq!(slot, 0);
        let mut data = self.lock();
        let left = insert_into_slot(std::slice::from_mut(&mut data.item), 0, stack, simulate);
        if !simulate && left.item_count != stack.item_count {
            self.changed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        left
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        debug_assert_eq!(slot, 0);
        let mut data = self.lock();
        let taken = extract_from_slot(std::slice::from_mut(&mut data.item), 0, amount, simulate);
        if !simulate && !taken.is_empty() {
            self.changed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        taken
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        SLOT_LIMIT
    }

    fn is_item_valid(&self, _slot: usize, _stack: &ItemStack) -> bool {
        true
    }
}

impl KineticEntity for AugerShaftBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `calculateStressApplied`: `SimStress.setImpact(0.5)`.
    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for AugerShaftBlockEntity {
    /// `tick`.
    fn tick(&self, world: &Arc<World>) {
        let attend = {
            let mut data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            count_down(&mut data, false)
        };
        if attend {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        if self
            .changed
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            self.sync(world);
        }
        self.transport(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let auger = Self::new(position);
        let mut data = auger.lock();
        if let Some(inventory) = nbt.get_compound("Inventory")
            && let Some(item) = inventory.get_compound("item")
            && let Some(stack) = ItemStack::read_item_stack(item)
        {
            data.item = stack;
        }
        if let Some(actors) = nbt.get_compound("ActorInventory") {
            data.stored_count = actors.get_int("Stored Count").unwrap_or(0);
            for tag in actors.get_list("Items").unwrap_or(&[]) {
                let Some(item) = tag.extract_compound() else {
                    continue;
                };
                let Some(index) = item
                    .get_int("index")
                    .and_then(|index| usize::try_from(index).ok())
                else {
                    continue;
                };
                let Some(slot) = data.actors.get_mut(index) else {
                    continue;
                };
                if let Some(stack) = item
                    .get_compound("item")
                    .and_then(ItemStack::read_item_stack)
                {
                    *slot = stack;
                }
            }
        }
        data.progress = nbt.get_float("Progress").unwrap_or(0.0);
        data.previous = data.progress;
        drop(data);
        *auger
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        auger
    }

    /// `destroy`: what the auger carries goes, unless the wrench is
    /// changing it or another auger takes its place.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let new_block = Block::from_state_id(world.get_block_state_id(position));
        if is_auger(new_block.name) {
            return;
        }
        if !self.lock().wrenched {
            let (item, actors) = {
                let data = self.lock();
                (data.item.clone(), data.actors.clone())
            };
            for stack in std::iter::once(item).chain(actors) {
                if !stack.is_empty() {
                    world.drop_stack(position, stack);
                }
            }
        }
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`: the client draws the stack by it.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write(&mut nbt, true);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `AugerShaftBlock` and `AugerCogBlock`, a
/// `RotatedPillarKineticBlock` in a line.
pub struct AugerShaftBlock;

impl BlockMetadata for AugerShaftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[SHAFT, COG])
    }
}

impl BlockBehaviour for AugerShaftBlock {
    /// `RotatedPillarKineticBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        crate::mods::create::kinetics::blocks::shaft_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `updateShape` runs when a neighbour changes: the auger's place in its
    /// line, and which of its sides a funnel or a chute looks at.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let next = args.world.update_from_neighbor_shapes(state, args.position);
        if next != state {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        update_shape(args.world, args.state_id, args.position, args.direction)
    }

    /// `useItemOn`: a wrench takes an encased auger's casing off, an
    /// industrial iron block gives it one, and a wrench otherwise swaps the
    /// shaft and the cogwheel; a sneaking wrench takes it off.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        let encased = mods::state_prop(state, "encased") == Some("true");
        let wrench = wrench::is_wrench(args.item_stack);
        if encased && wrench {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if let Some(next) = crate::mods::simulated::directional_axis::with(
                args.block, state, "encased", "false",
            ) {
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                let iron = Block::from_registry_key(INDUSTRIAL_IRON)
                    .map_or(state, |iron| iron.default_state.id);
                crate::mods::create::kinetics::relays::destroy_particles(
                    args.world,
                    args.position,
                    iron,
                );
            }
            return BlockActionResult::SuccessServer;
        }
        if !encased && is_item(args.item_stack, INDUSTRIAL_IRON) {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if let Some(next) =
                crate::mods::simulated::directional_axis::with(args.block, state, "encased", "true")
            {
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            }
            play_named_sound(
                args.world,
                "simulated:auger_shaft_encasing",
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                0.5,
                1.05,
                None,
            );
            return BlockActionResult::SuccessServer;
        }
        if !wrench {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        transform(&args)
    }
}

/// `onWrenched`, as `transformAuger` has it: the shaft becomes a cogwheel or
/// the other way round, keeping its axis and what it carries.
fn transform(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if !args.player.may_build() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let Some(auger) = AugerShaftBlockEntity::at(args.world, args.position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let state = args.world.get_block_state_id(args.position);
    let other = if args.block.name == COG { SHAFT } else { COG };
    let Some(other) = Block::from_registry_key(other) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let kept = auger.lock().clone();
    auger.lock().wrenched = true;
    let props: Vec<(&str, &str)> = mods::state_props(state)
        .iter()
        .map(|(key, value)| (*key, *value))
        .collect();
    let next = mods::state_with(other, &props).map_or(other.default_state.id, |next| next.id);
    let before = state;
    let result = wrench::apply(args.world, args.block, args.position, before, next);
    if let Some(fresh) = AugerShaftBlockEntity::at(args.world, args.position) {
        let mut data = fresh.lock();
        *data = kept;
        data.wrenched = false;
        drop(data);
        fresh.sync(args.world);
    }
    result
}

/// The auger items: an auger in hand on an auger goes on at the end of its
/// line, as `AugerShaftBlock.PlacementHelper` on `PoleHelper` has it.
pub struct AugerItem;

impl ItemMetadata for AugerItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("simulated", &[SHAFT, COG])
    }
}

impl ItemBehaviour for AugerItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        cursor_pos: Vector3<f32>,
        block: &Block,
        _server: &Server,
    ) -> BlockActionResult {
        if !player.may_build() || player.get_entity().is_sneaking() || !is_auger(block.name) {
            return BlockActionResult::Pass;
        }
        let world = player.world();
        let Some((positive, _)) = axis_ends(world.get_block_state_id(&location)) else {
            return BlockActionResult::Pass;
        };
        let axis = positive.to_axis();
        let Some(held) = Block::from_registry_key(item.item.registry_key()) else {
            return BlockActionResult::Pass;
        };
        let new_state = crate::mods::simulated::directional_axis::with(
            held,
            held.default_state.id,
            "axis",
            axis_name(axis),
        )
        .unwrap_or(held.default_state.id);
        let mut target = None;
        for direction in ordered_by_distance(cursor_pos, |d| d.to_axis() == axis) {
            let mut check = location.offset(direction.to_offset());
            let mut poles = 0;
            while connects(world.as_ref(), &check, world.get_block_state_id(&location)) {
                poles += 1;
                check = check.offset(direction.to_offset());
            }
            if poles >= PLACEMENT_ASSIST_RANGE {
                continue;
            }
            let mut new_pos = location;
            for _ in 0..=poles {
                new_pos = new_pos.offset(direction.to_offset());
            }
            let (_, at) = world.get_block_and_state(&new_pos);
            if at.is_air() || at.replaceable() {
                target = Some((new_pos, new_state));
                break;
            }
        }
        let Some((new_pos, new_state)) = target else {
            return BlockActionResult::Pass;
        };
        place_by_helper(
            &world,
            player,
            item,
            new_pos,
            new_state,
            Sound::BlockNetheriteBlockPlace,
        )
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
