//! Create's item drain, spout, and honey / chocolate fluid blocks and buckets.
//!
//! Ported from `com.simibubi.create.content.fluids.drain`, `spout`, and
//! `AllFluids` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::{
    FluidHandler, FluidStack, FluidTank, canonical_fluid, fill_item_with_fluid, fluid_from_item,
    read_tank_list, write_tank_list,
};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnStateReplacedArgs,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::kinetics::belt::{self, TransportedItemStack};
use crate::mods::create::kinetics::{BeltProcessor, Processing, TransportedResult};
use crate::mods::create::logistics::inventory::{self, ItemHandler};
use crate::mods::create::wrench;
use crate::world::World;

/// Block / BE / Item registry IDs.
pub const ITEM_DRAIN: &str = "create:item_drain";
pub const SPOUT: &str = "create:spout";
pub const HONEY: &str = "create:honey";
pub const CHOCOLATE: &str = "create:chocolate";
pub const HONEY_BUCKET: &str = "create:honey_bucket";
pub const CHOCOLATE_BUCKET: &str = "create:chocolate_bucket";

/// `ItemDrainBlockEntity.FILLING_TIME` / `SpoutBlockEntity.FILLING_TIME`.
const FILLING_TIME: i32 = 20;

// ---------------------------------------------------------------------------
// Item Drain
// ---------------------------------------------------------------------------

struct DrainData {
    processing_ticks: i32,
    held: Option<TransportedItemStack>,
}

/// Create's `ItemDrainBlockEntity` (`create:item_drain`).
pub struct ItemDrainBlockEntity {
    position: BlockPos,
    tank: FluidTank,
    data: Mutex<DrainData>,
}

impl ItemDrainBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            tank: FluidTank::new(1500),
            data: Mutex::new(DrainData {
                processing_ticks: 0,
                held: None,
            }),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.processing_ticks = nbt.get_int("ProcessingTicks").unwrap_or(0);
        if let Some(held) = nbt.get_compound("HeldItem") {
            d.held = TransportedItemStack::from_nbt(held);
        }
        drop(d);
        read_tank_list(nbt, "Tanks", std::slice::from_ref(&be.tank));
        be
    }

    #[must_use]
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        Arc::new(DrainFluidHandler {
            drain: Arc::clone(self),
            world: Arc::clone(world),
        })
    }

    #[must_use]
    pub fn can_accept_item(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .is_none()
    }

    pub fn insert_direct(
        &self,
        world: &Arc<World>,
        stack: &ItemStack,
        side: BlockDirection,
        simulate: bool,
    ) -> ItemStack {
        if stack.is_empty() {
            return stack.clone();
        }
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.held.is_some() {
            return stack.clone();
        }
        let take = if fluid_from_item(stack).is_some() {
            1
        } else {
            stack.item_count
        };
        if !simulate {
            let mut t = TransportedItemStack::new(stack.copy_with_count(take));
            t.inserted_from = side;
            t.belt_position = 0.0;
            t.prev_belt_position = 0.0;
            d.held = Some(t);
            drop(d);
            self.sync(world);
        }
        let rem = stack.item_count - take;
        if rem == 0 {
            ItemStack::EMPTY.clone()
        } else {
            stack.copy_with_count(rem)
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn comparator_level(&self) -> u8 {
        let f = self.tank.fluid();
        if f.is_empty() {
            return 0;
        }
        let frac = (f.amount as f32 / self.tank.capacity().max(1) as f32).clamp(0.0, 1.0);
        (1.0 + frac * 14.0).floor().clamp(0.0, 15.0) as u8
    }

    fn tick_drain(&self, world: &Arc<World>) {
        let (eject, changed) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(mut held) = d.held.take() else {
                d.processing_ticks = 0;
                return;
            };
            let mut ticks = d.processing_ticks;
            let mut changed = false;
            let mut eject: Option<(ItemStack, BlockDirection)> = None;
            if ticks > 0 {
                if ticks > 5 {
                    // Check tank can fit the fluid; stall at 20 if full.
                    if let Some((fluid, _)) = fluid_from_item(&held.stack) {
                        if self.tank.fill(&fluid, true) < fluid.amount {
                            d.processing_ticks = FILLING_TIME;
                            d.held = Some(held);
                            return;
                        }
                    } else {
                        ticks = 0;
                    }
                }
                ticks -= 1;
                if ticks == 5
                    && let Some((fluid, out_item)) = fluid_from_item(&held.stack)
                    && self.tank.fill(&fluid, true) >= fluid.amount
                {
                    let _ = self.tank.fill(&fluid, false);
                    if out_item.is_empty() {
                        d.processing_ticks = 0;
                        drop(d);
                        self.sync(world);
                        return;
                    }
                    held.stack = out_item;
                    changed = true;
                }
            } else {
                held.prev_belt_position = held.belt_position;
                let prev = held.belt_position;
                held.belt_position += 0.125;
                if prev < 0.5 && held.belt_position >= 0.5 && fluid_from_item(&held.stack).is_some()
                {
                    held.belt_position = 0.5;
                    ticks = FILLING_TIME;
                    changed = true;
                }
                if held.belt_position >= 1.0 {
                    let out_dir = held.inserted_from.opposite();
                    eject = Some((
                        std::mem::replace(&mut held.stack, ItemStack::EMPTY.clone()),
                        out_dir,
                    ));
                    changed = true;
                }
            }
            d.processing_ticks = if eject.is_some() { 0 } else { ticks };
            if eject.is_none() {
                d.held = Some(held);
            }
            (eject, changed)
        };
        if let Some((stack, out_dir)) = eject {
            let target = self.position.offset(out_dir.to_offset());
            let mut rem = stack;
            if let Some(direct) = belt::direct_input_at(world, &target) {
                rem = belt::handle_insertion_stack(&direct, world, &rem, out_dir, false);
            }
            if !rem.is_empty() {
                let vel = out_dir.to_offset().to_f64() * 0.1;
                world.drop_stack_at(
                    self.position.to_centered_f64() + out_dir.to_offset().to_f64() * 0.6,
                    vel,
                    rem,
                );
            }
        }
        if changed {
            self.sync(world);
        }
    }
}

/// Extract-only fluid handler for `ItemDrainBlockEntity`.
struct DrainFluidHandler {
    drain: Arc<ItemDrainBlockEntity>,
    world: Arc<World>,
}

impl FluidHandler for DrainFluidHandler {
    fn tanks(&self) -> usize {
        1
    }

    fn fluid_in_tank(&self, tank: usize) -> FluidStack {
        if tank != 0 {
            FluidStack::EMPTY
        } else {
            self.drain.tank.fluid()
        }
    }

    fn tank_capacity(&self, tank: usize) -> i32 {
        if tank != 0 {
            0
        } else {
            self.drain.tank.capacity()
        }
    }

    fn fill(&self, _resource: &FluidStack, _simulate: bool) -> i32 {
        0
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        let out = self.drain.tank.drain(max_drain, simulate);
        if !simulate && !out.is_empty() {
            self.drain.sync(&self.world);
            self.world.update_neighbors(&self.drain.position, None);
        }
        out
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        let out = self.drain.tank.drain_matching(resource, simulate);
        if !simulate && !out.is_empty() {
            self.drain.sync(&self.world);
            self.world.update_neighbors(&self.drain.position, None);
        }
        out
    }
}

impl ItemHandler for ItemDrainBlockEntity {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        if slot != 0 {
            return ItemStack::EMPTY.clone();
        }
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .as_ref()
            .map_or_else(|| ItemStack::EMPTY.clone(), |h| h.stack.clone())
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if slot != 0 || stack.is_empty() {
            return stack.clone();
        }
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.held.is_some() {
            return stack.clone();
        }
        let take = if fluid_from_item(stack).is_some() {
            1
        } else {
            stack.item_count
        };
        if !simulate {
            let mut t = TransportedItemStack::new(stack.copy_with_count(take));
            t.belt_position = 0.0;
            d.held = Some(t);
        }
        let rem = stack.item_count - take;
        if rem == 0 {
            ItemStack::EMPTY.clone()
        } else {
            stack.copy_with_count(rem)
        }
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if slot != 0 || amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.processing_ticks > 0 {
            return ItemStack::EMPTY.clone();
        }
        let Some(held) = d.held.as_mut() else {
            return ItemStack::EMPTY.clone();
        };
        let take = amount.min(held.stack.item_count);
        let out = held.stack.copy_with_count(take);
        if !simulate {
            held.stack.decrement(take);
            if held.stack.is_empty() {
                d.held = None;
            }
        }
        out
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }

    fn is_item_valid(&self, slot: usize, _stack: &ItemStack) -> bool {
        slot == 0
    }
}

impl BlockEntity for ItemDrainBlockEntity {
    fn resource_location(&self) -> &'static str {
        ITEM_DRAIN
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.tick_drain(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("ProcessingTicks", d.processing_ticks);
        if let Some(ref held) = d.held {
            nbt.put_compound("HeldItem", held.nbt());
        }
        drop(d);
        write_tank_list(nbt, "Tanks", std::slice::from_ref(&self.tank));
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
pub fn drain_at(world: &World, pos: &BlockPos) -> Option<Arc<ItemDrainBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `ItemDrainBlock` (`create:item_drain`).
pub struct ItemDrainBlock;

impl BlockMetadata for ItemDrainBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ITEM_DRAIN])
    }
}

impl BlockBehaviour for ItemDrainBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(ItemDrainBlockEntity::new(*args.position)));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(drain) = drain_at(args.world, args.position)
        {
            let held = drain
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .held
                .take();
            if let Some(h) = held
                && !h.stack.is_empty()
            {
                args.world.drop_stack_at(
                    args.position.to_centered_f64(),
                    Vector3::default(),
                    h.stack,
                );
            }
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        let Some(drain) = drain_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let taken = drain
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .take();
        if let Some(mut h) = taken
            && !h.stack.is_empty()
        {
            if !args.player.inventory.insert_stack_anywhere(&mut h.stack) && !h.stack.is_empty() {
                args.world.drop_stack_at(
                    args.position.to_centered_f64(),
                    Vector3::default(),
                    h.stack,
                );
            }
            drain.sync(args.world);
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let Some(drain) = drain_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if let Some((fluid, empty_container)) = fluid_from_item(args.item_stack)
            && drain.tank.fill(&fluid, true) >= fluid.amount
        {
            let _ = drain.tank.fill(&fluid, false);
            if args.player.gamemode.load() != GameMode::Creative {
                if args.item_stack.item_count == 1 {
                    *args.item_stack = empty_container;
                } else {
                    args.item_stack.decrement(1);
                    let mut give = empty_container;
                    if !args.player.inventory.insert_stack_anywhere(&mut give) && !give.is_empty() {
                        args.world.drop_stack_at(
                            args.position.to_centered_f64(),
                            Vector3::default(),
                            give,
                        );
                    }
                }
            }
            drain.sync(args.world);
            args.world.update_neighbors(args.position, None);
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(drain_at(args.world, args.position).map_or(0, |d| d.comparator_level()))
    }
}

// ---------------------------------------------------------------------------
// Spout
// ---------------------------------------------------------------------------

/// Create's `SpoutBlockEntity` (`create:spout`).
pub struct SpoutBlockEntity {
    position: BlockPos,
    tank: FluidTank,
    processing_ticks: Mutex<i32>,
}

impl SpoutBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            tank: FluidTank::new(1000),
            processing_ticks: Mutex::new(-1),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.processing_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("ProcessingTicks").unwrap_or(-1);
        read_tank_list(nbt, "Tanks", std::slice::from_ref(&be.tank));
        be
    }

    #[must_use]
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        Arc::new(SpoutFluidHandler {
            spout: Arc::clone(self),
            world: Arc::clone(world),
        })
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn comparator_level(&self) -> u8 {
        let f = self.tank.fluid();
        if f.is_empty() {
            return 0;
        }
        let frac = (f.amount as f32 / self.tank.capacity().max(1) as f32).clamp(0.0, 1.0);
        (1.0 + frac * 14.0).floor().clamp(0.0, 15.0) as u8
    }

    /// `AllBlockSpoutingBehaviours`: fills blocks 2 below (dirt->mud, farmland, cauldron).
    fn tick_block_spouting(&self, world: &Arc<World>) {
        let target = self.position.down_height(2);
        let available = self.tank.fluid();
        if available.is_empty() {
            return;
        }
        let Some((next_state, cost)) = block_spouting_result(world, &target, &available) else {
            return;
        };
        let mut ticks = self
            .processing_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ticks == -1 {
            *ticks = FILLING_TIME;
            drop(ticks);
            self.sync(world);
        } else if *ticks == 5 {
            *ticks -= 1;
            drop(ticks);
            let _ = self.tank.drain(cost, false);
            world.set_block_state(&target, next_state, BlockFlags::NOTIFY_ALL);
            self.sync(world);
            world.update_neighbors(&self.position, None);
        }
    }
}

fn block_spouting_result(
    world: &World,
    pos: &BlockPos,
    available: &FluidStack,
) -> Option<(pumpkin_data::BlockStateId, i32)> {
    let (block, state) = world.get_block_and_state(pos);
    let fluid = canonical_fluid(&available.id);
    if fluid == "minecraft:water" {
        if matches!(block.id, id if id == Block::DIRT.id || id == Block::COARSE_DIRT.id || id == Block::ROOTED_DIRT.id)
            && available.amount >= 250
        {
            return Some((Block::MUD.default_state.id, 250));
        }
        if block.id == Block::CAULDRON.id && available.amount >= 250 {
            return Some((Block::WATER_CAULDRON.default_state.id, 250));
        }
    }
    if fluid == "minecraft:lava" && block.id == Block::CAULDRON.id && available.amount >= 1000 {
        return Some((Block::LAVA_CAULDRON.default_state.id, 1000));
    }
    let _ = state;
    None
}

impl BeltProcessor for SpoutBlockEntity {
    fn received(
        &self,
        _world: &Arc<World>,
        item: &mut TransportedItemStack,
        _space: &BlockPos,
    ) -> (Processing, TransportedResult) {
        let fluid = self.tank.fluid();
        if fluid.is_empty() {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        if fill_item_with_fluid(&item.stack, &fluid).is_some() {
            (Processing::Hold, TransportedResult::DoNothing)
        } else {
            (Processing::Pass, TransportedResult::DoNothing)
        }
    }

    fn held(
        &self,
        world: &Arc<World>,
        item: &mut TransportedItemStack,
        _space: &BlockPos,
    ) -> (Processing, TransportedResult) {
        let fluid = self.tank.fluid();
        let Some((filled_stack, cost)) = fill_item_with_fluid(&item.stack, &fluid) else {
            return (Processing::Pass, TransportedResult::DoNothing);
        };
        let mut ticks = self
            .processing_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ticks == -1 {
            *ticks = FILLING_TIME;
            drop(ticks);
            self.sync(world);
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        if *ticks != 5 {
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        *ticks -= 1;
        drop(ticks);
        let _ = self.tank.drain(cost, false);
        self.sync(world);
        world.update_neighbors(&self.position, None);

        let mut output = item.similar(filled_stack);
        output.locked = false;
        let mut rem = item.clone();
        rem.stack.decrement(1);
        let held = (!rem.stack.is_empty()).then_some(rem);
        (
            Processing::Hold,
            TransportedResult::Convert {
                outputs: vec![output],
                held,
            },
        )
    }
}

struct SpoutFluidHandler {
    spout: Arc<SpoutBlockEntity>,
    world: Arc<World>,
}

impl FluidHandler for SpoutFluidHandler {
    fn tanks(&self) -> usize {
        1
    }

    fn fluid_in_tank(&self, tank: usize) -> FluidStack {
        if tank != 0 {
            FluidStack::EMPTY
        } else {
            self.spout.tank.fluid()
        }
    }

    fn tank_capacity(&self, tank: usize) -> i32 {
        if tank != 0 {
            0
        } else {
            self.spout.tank.capacity()
        }
    }

    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        let filled = self.spout.tank.fill(resource, simulate);
        if !simulate && filled > 0 {
            self.spout.sync(&self.world);
            self.world.update_neighbors(&self.spout.position, None);
        }
        filled
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        let out = self.spout.tank.drain(max_drain, simulate);
        if !simulate && !out.is_empty() {
            self.spout.sync(&self.world);
            self.world.update_neighbors(&self.spout.position, None);
        }
        out
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        let out = self.spout.tank.drain_matching(resource, simulate);
        if !simulate && !out.is_empty() {
            self.spout.sync(&self.world);
            self.world.update_neighbors(&self.spout.position, None);
        }
        out
    }
}

impl BlockEntity for SpoutBlockEntity {
    fn resource_location(&self) -> &'static str {
        SPOUT
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        // Count down processing ticks when active.
        let mut ticks = self
            .processing_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ticks >= 0 {
            *ticks -= 1;
            if *ticks < 0 {
                *ticks = -1;
            }
        }
        drop(ticks);
        // Only run direct block spouting if no belt/depot sits 2 blocks below.
        let below2 = self.position.down_height(2);
        if !matches!(
            world.get_block(&below2).name,
            "create:belt" | "create:depot"
        ) {
            self.tick_block_spouting(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int(
            "ProcessingTicks",
            *self
                .processing_ticks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        write_tank_list(nbt, "Tanks", std::slice::from_ref(&self.tank));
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

    fn belt_processor(&self) -> Option<&dyn BeltProcessor> {
        Some(self)
    }
}

#[must_use]
pub fn spout_at(world: &World, pos: &BlockPos) -> Option<Arc<SpoutBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `SpoutBlock` (`create:spout`).
pub struct SpoutBlock;

impl BlockMetadata for SpoutBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[SPOUT])
    }
}

impl BlockBehaviour for SpoutBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SpoutBlockEntity::new(*args.position)));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(spout_at(args.world, args.position).map_or(0, |s| s.comparator_level()))
    }
}

// ---------------------------------------------------------------------------
// Honey & Chocolate fluid blocks and buckets
// ---------------------------------------------------------------------------

/// `create:honey` and `create:chocolate` liquid blocks: react with adjacent lava
/// into `create:limestone` / `create:scoria`.
pub struct CreateFluidBlock;

impl BlockMetadata for CreateFluidBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[HONEY, CHOCOLATE])
    }
}

impl BlockBehaviour for CreateFluidBlock {
    fn on_neighbor_update(&self, args: crate::block::OnNeighborUpdateArgs<'_>) {
        for dir in BlockDirection::all() {
            let adj = args.position.offset(dir.to_offset());
            if args.world.get_block(&adj).id == Block::LAVA.id {
                let result = if args.block.name == HONEY {
                    "create:limestone"
                } else {
                    "create:scoria"
                };
                if let Some(stone) = Block::from_registry_key(result) {
                    args.world.set_block_state(
                        args.position,
                        stone.default_state.id,
                        BlockFlags::NOTIFY_ALL,
                    );
                }
                return;
            }
        }
    }
}

/// `create:honey_bucket` and `create:chocolate_bucket` placement items.
pub struct CreateBucketItem;

impl ItemMetadata for CreateBucketItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[HONEY_BUCKET, CHOCOLATE_BUCKET])
    }
}

impl ItemBehaviour for CreateBucketItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        let world = player.world();
        let target = if world.get_block_state(&location).replaceable() {
            location
        } else {
            location.offset(face.to_offset())
        };
        if !world.get_block_state(&target).replaceable() {
            return BlockActionResult::Pass;
        }
        let block_name = if item.item.registry_key == HONEY_BUCKET {
            HONEY
        } else {
            CHOCOLATE
        };
        let Some(fluid_block) = Block::from_registry_key(block_name) else {
            return BlockActionResult::Pass;
        };
        world.set_block_state(
            &target,
            fluid_block.default_state.id,
            BlockFlags::NOTIFY_ALL,
        );
        world.play_sound_fine(
            Sound::ItemBucketEmpty,
            SoundCategory::Blocks,
            &target.to_centered_f64(),
            1.0,
            1.0,
        );
        if player.gamemode.load() != GameMode::Creative {
            *item = ItemStack::new(1, &Item::BUCKET);
        }
        BlockActionResult::SuccessServer
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
