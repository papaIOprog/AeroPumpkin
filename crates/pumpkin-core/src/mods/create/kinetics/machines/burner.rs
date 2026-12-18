//! Create's blaze burner (`create:blaze_burner` and `create:lit_blaze_burner`),
//! ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.processing.burner`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::data_component_impl::{CookingFuelImpl, IDSet, ToolImpl};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::HeatLevel;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::entities::mob_spawner::MobSpawnerBlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnPlaceArgs, PathComputationType,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::set_props;
use crate::mods::create::kinetics::machines::basin;
use crate::mods::create::logistics::inventory;
use crate::mods::create::logistics::stock_ticker;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::direction_name;
use crate::world::World;

pub const BLAZE_BURNER: &str = "create:blaze_burner";
pub const LIT_BLAZE_BURNER: &str = "create:lit_blaze_burner";
/// `AllBlockEntityTypes.HEATER`.
pub const HEATER: &str = "create:blaze_heater";
/// `AllItems.EMPTY_BLAZE_BURNER`.
pub const EMPTY_BLAZE_BURNER: &str = "create:empty_blaze_burner";
/// `AllItems.CREATIVE_BLAZE_CAKE`.
const CREATIVE_BLAZE_CAKE: &str = "create:creative_blaze_cake";
/// `AllTags.AllEntityTags.BLAZE_BURNER_CAPTURABLE`.
const CAPTURABLE_TAG: &str = "create:blaze_burner_capturable";

/// `BlazeBurnerBlockEntity.MAX_HEAT_CAPACITY`.
const MAX_HEAT_CAPACITY: i32 = 10_000;
/// `BlazeBurnerBlockEntity.INSERTION_THRESHOLD`.
const INSERTION_THRESHOLD: i32 = 500;
/// `SmartBlockEntity.lazyTickRate` default.
const LAZY_TICK_RATE: i32 = 10;
/// `CreateDataMaps.SUPERHEATED_BLAZE_BURNER_FUELS`, the pack's data map:
/// its one fuel and the ticks it burns.
const SUPERHEATED_FUEL: (&str, i32) = ("create:blaze_cake", 3200);
/// Aeronautics' `neoforge:data_maps/item/furnace_fuels.json`: every
/// envelope burns as long as a plank.
const ENVELOPE_BURN_TIME: i32 = 100;
/// `Iterate.horizontalDirections`.
const HORIZONTAL: [BlockDirection; 4] = [
    BlockDirection::North,
    BlockDirection::East,
    BlockDirection::South,
    BlockDirection::West,
];

/// `BlazeBurnerBlockEntity.FuelType`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum FuelType {
    #[default]
    None,
    Normal,
    Special,
}

/// What a burner remembers of its fuel and its dress.
#[derive(Default)]
struct BurnerState {
    fuel: FuelType,
    remaining: i32,
    creative: bool,
    goggles: bool,
    /// `hat` (`TrainHat`).
    hat: bool,
    stock_keeper: bool,
}

/// Create's `BlazeBurnerBlockEntity`, of a burner that holds a blaze.
pub struct BlazeBurnerBlockEntity {
    position: BlockPos,
    state: Mutex<BurnerState>,
    changed: AtomicBool,
    lazy_counter: AtomicI32,
}

impl BlazeBurnerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(BurnerState::default()),
            changed: AtomicBool::new(false),
            lazy_counter: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let burner = Self::new(position);
        let mut state = burner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.fuel = match nbt.get_int("fuelLevel").unwrap_or(0) {
            2 => FuelType::Special,
            1 => FuelType::Normal,
            _ => FuelType::None,
        };
        state.remaining = nbt.get_int("burnTimeRemaining").unwrap_or(0);
        state.creative = nbt.get_bool("isCreative").unwrap_or(false);
        state.goggles = nbt.has("Goggles");
        state.hat = nbt.has("TrainHat");
        drop(state);
        burner
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `getHeatLevelFromBlock`.
    fn heat_level_from_block(&self, world: &World) -> HeatLevel {
        heat_level(world.get_block_state_id(&self.position)).unwrap_or(HeatLevel::None)
    }

    /// `getHeatLevel`: the heat the block shows for what is burning.
    fn heat_level(&self) -> HeatLevel {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match state.fuel {
            FuelType::Special => HeatLevel::Seething,
            FuelType::Normal if is_low(state.remaining) => HeatLevel::Fading,
            FuelType::Normal => HeatLevel::Kindled,
            FuelType::None => HeatLevel::Smouldering,
        }
    }

    /// `updateBlockState`.
    fn update_block_state(&self, world: &Arc<World>) {
        self.set_block_heat(world, self.heat_level());
    }

    /// `setBlockHeat`.
    fn set_block_heat(&self, world: &Arc<World>, heat: HeatLevel) {
        if self.heat_level_from_block(world) == heat {
            return;
        }
        let state_id = world.get_block_state_id(&self.position);
        let block = Block::from_state_id(state_id);
        world.set_block_state(
            &self.position,
            set_props(block, state_id, &[("blaze", heat_name(heat))]),
            BlockFlags::NOTIFY_ALL,
        );
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `tick`: the fuel burns down; a special fuel that ran out goes on as a
    /// normal one for half the capacity, any other as nothing.
    fn tick_burner(&self, world: &Arc<World>) {
        let should_update = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.creative {
                return;
            }
            if state.remaining > 0 {
                state.remaining -= 1;
            }
            if state.remaining > 0 {
                // Only a normal fuel fades, so the block follows it each tick.
                state.fuel == FuelType::Normal
            } else {
                if state.fuel == FuelType::Special {
                    state.fuel = FuelType::Normal;
                    state.remaining = MAX_HEAT_CAPACITY / 2;
                } else {
                    state.fuel = FuelType::None;
                }
                true
            }
        };
        if should_update {
            self.update_block_state(world);
        }
    }

    /// `tryUpdateFuel`: whether `stack` is a fuel the burner takes now.
    fn try_update_fuel(&self, stack: &ItemStack, force_overflow: bool, simulate: bool) -> bool {
        let (new_fuel, mut burn_time) = fuel_of(stack);
        if new_fuel == FuelType::None {
            return false;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.creative || new_fuel < state.fuel {
            return false;
        }
        if new_fuel == state.fuel {
            if state.remaining <= INSERTION_THRESHOLD {
                burn_time += state.remaining;
            } else if force_overflow && new_fuel == FuelType::Normal {
                if state.remaining < MAX_HEAT_CAPACITY {
                    burn_time = (state.remaining + burn_time).min(MAX_HEAT_CAPACITY);
                } else {
                    burn_time = state.remaining;
                }
            } else {
                return false;
            }
        }
        if simulate {
            return true;
        }
        state.fuel = new_fuel;
        state.remaining = burn_time;
        true
    }

    /// `BlazeBurnerBlock.tryInsert`: the stack fuels the burner; whether it
    /// did, which is what the block consumes an item for.
    fn try_insert(
        self: &Arc<Self>,
        world: &Arc<World>,
        stack: &ItemStack,
        force_overflow: bool,
        simulate: bool,
    ) -> bool {
        if is_item(stack, CREATIVE_BLAZE_CAKE) {
            if !simulate {
                self.apply_creative_fuel(world);
            }
            return true;
        }
        if !self.try_update_fuel(stack, force_overflow, simulate) {
            return false;
        }
        if simulate {
            return true;
        }
        let previous = self.heat_level_from_block(world);
        self.play_blaze_shoot(world);
        self.update_block_state(world);
        if previous != self.heat_level_from_block(world) {
            world.play_sound_fine(
                Sound::EntityBlazeAmbient,
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.125 + rand::random::<f32>() * 0.125,
                1.15 - rand::random::<f32>() * 0.25,
            );
        }
        self.changed.store(true, Ordering::Relaxed);
        true
    }

    /// `applyCreativeFuel`.
    fn apply_creative_fuel(&self, world: &Arc<World>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.fuel = FuelType::None;
        state.remaining = 0;
        state.creative = true;
        drop(state);
        let mut next = self.heat_level_from_block(world).next_active_level();
        if next == HeatLevel::Fading {
            next = next.next_active_level();
        }
        self.play_blaze_shoot(world);
        self.set_block_heat(world, next);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `playSound`.
    fn play_blaze_shoot(&self, world: &Arc<World>) {
        world.play_sound_fine(
            Sound::EntityBlazeShoot,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            0.125 + rand::random::<f32>() * 0.125,
            0.75 - rand::random::<f32>() * 0.25,
        );
    }
}

/// `getHeatLevel`'s `lowPercent`: less than 1.25 % of the capacity left.
fn is_low(remaining: i32) -> bool {
    f64::from(remaining) / f64::from(MAX_HEAT_CAPACITY) < 0.0125
}

/// `IItemExtension.getBurnTime(RecipeType.SMELTING)`: what a furnace burns
/// `stack` for, in ticks. Aeronautics' `furnace_fuels` data map has the
/// envelopes burn, which the dump does not carry.
#[must_use]
pub(in crate::mods) fn burn_time(stack: &ItemStack) -> i32 {
    if crate::mods::aeronautics::envelope::colour_of(stack.item.registry_key).is_some() {
        return ENVELOPE_BURN_TIME;
    }
    stack
        .get_data_component::<CookingFuelImpl>()
        .map_or(0, |fuel| i32::from(fuel.get_burn_ticks(false)))
}

/// The pack's `create:superheated_blaze_burner_fuels` data map: the ticks
/// `stack` burns superheated, 0 for anything but its one fuel.
#[must_use]
pub(in crate::mods) fn superheated_burn_time(stack: &ItemStack) -> i32 {
    if is_item(stack, SUPERHEATED_FUEL.0) {
        SUPERHEATED_FUEL.1
    } else {
        0
    }
}

/// `BlazeBurnerBlockEntity.tryUpdateFuel`'s lookup: the superheated fuel of
/// the pack's data map, else what a furnace burns.
fn fuel_of(stack: &ItemStack) -> (FuelType, i32) {
    if is_item(stack, SUPERHEATED_FUEL.0) {
        return (FuelType::Special, SUPERHEATED_FUEL.1);
    }
    let burn_time = burn_time(stack);
    if burn_time > 0 {
        (FuelType::Normal, burn_time)
    } else {
        (FuelType::None, 0)
    }
}

/// `BlazeBurnerBlock.getHeatLevelOf`: the `blaze` property of a burner's
/// state; `None` of any other block.
#[must_use]
pub fn heat_level(state: BlockStateId) -> Option<HeatLevel> {
    let level = match mods::state_prop(state, "blaze")? {
        "smouldering" => HeatLevel::Smouldering,
        "fading" => HeatLevel::Fading,
        "kindled" => HeatLevel::Kindled,
        "seething" => HeatLevel::Seething,
        _ => HeatLevel::None,
    };
    Some(level)
}

const fn heat_name(level: HeatLevel) -> &'static str {
    match level {
        HeatLevel::None => "none",
        HeatLevel::Smouldering => "smouldering",
        HeatLevel::Fading => "fading",
        HeatLevel::Kindled => "kindled",
        HeatLevel::Seething => "seething",
    }
}

impl BlockEntity for BlazeBurnerBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        let next = self.lazy_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if next >= LAZY_TICK_RATE {
            self.lazy_counter.store(0, Ordering::Relaxed);
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stock_keeper = stock_ticker_beside(world, self.position).is_some();
        }
        self.tick_burner(world);
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.creative {
            nbt.put_bool("isCreative", true);
        } else {
            nbt.put_int("fuelLevel", state.fuel as i32);
            nbt.put_int("burnTimeRemaining", state.remaining);
        }
        if state.goggles {
            nbt.put_bool("Goggles", true);
        }
        if state.hat {
            nbt.put_bool("TrainHat", true);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        HEATER
    }

    fn get_position(&self) -> BlockPos {
        self.position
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

/// `BlazeBurnerBlockEntity.getStockTicker`: the stock ticker beside the
/// burner.
#[must_use]
fn stock_ticker_beside(world: &World, position: BlockPos) -> Option<BlockPos> {
    HORIZONTAL.into_iter().find_map(|side| {
        let at = position.offset(side.to_offset());
        (Block::from_state_id(world.get_block_state_id(&at)).name == stock_ticker::STOCK_TICKER)
            .then_some(at)
    })
}

/// `BlazeBurnerBlock.onPlace`: a basin placed on, or a burner placed under
/// one, has the basin hear of its neighbour.
fn notify_basin_above(world: &Arc<World>, position: &BlockPos) {
    if let Some(basin) = basin::basin_at(world, &position.up()) {
        basin.contents_changed();
    }
}

/// `BlazeBurnerBlock.tryInsert` as called by a mechanical arm
/// (`forceOverflow = false`, consumes one item on success).
#[must_use]
pub fn try_insert_from_arm(
    world: &Arc<World>,
    position: &BlockPos,
    stack: &ItemStack,
    simulate: bool,
) -> ItemStack {
    let Some(burner) = burner_at(world, position) else {
        return stack.clone();
    };
    if stack.is_empty() || !burner.try_insert(world, stack, false, simulate) {
        return stack.clone();
    }
    let mut remainder = stack.clone();
    remainder.decrement(1);
    remainder
}

/// The burner block entity at `position`.
#[must_use]
pub fn burner_at(world: &World, position: &BlockPos) -> Option<Arc<BlazeBurnerBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// `BlazeBurnerBlock.useItemOn`: goggles dress a lit burner, its keeper is
/// the stock ticker beside it, fuel goes in, and flint and steel light it.
fn burner_used(args: &mut UseWithItemArgs<'_>) -> BlockActionResult {
    let state = args.world.get_block_state_id(args.position);
    let heat = heat_level(state).unwrap_or(HeatLevel::None);
    let burner = burner_at(args.world, args.position);
    let pass = BlockActionResult::PassToDefaultBlockAction;

    if is_item(args.item_stack, "create:goggles") && heat != HeatLevel::None {
        let Some(burner) = burner else {
            return pass;
        };
        let worn = {
            let mut dress = burner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if dress.goggles {
                false
            } else {
                dress.goggles = true;
                true
            }
        };
        return if worn {
            burner.changed.store(true, Ordering::Relaxed);
            BlockActionResult::Success
        } else {
            pass
        };
    }

    if let Some(burner) = &burner
        && burner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stock_keeper
        && let Some(ticker) = stock_ticker_beside(args.world, *args.position)
    {
        stock_ticker::interact_at_ticker(args.player, ticker);
        return BlockActionResult::Success;
    }

    if args.item_stack.is_empty() && heat != HeatLevel::None {
        let Some(burner) = burner else {
            return pass;
        };
        let taken_off = {
            let mut dress = burner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if dress.goggles {
                dress.goggles = false;
                true
            } else {
                false
            }
        };
        return if taken_off {
            burner.changed.store(true, Ordering::Relaxed);
            BlockActionResult::Success
        } else {
            pass
        };
    }

    if heat == HeatLevel::None {
        if !is_item(args.item_stack, "minecraft:flint_and_steel") {
            return pass;
        }
        args.world.play_sound_fine(
            Sound::ItemFlintandsteelUse,
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            1.0,
            rand::random::<f32>() * 0.4 + 0.8,
        );
        if !args.player.is_creative() {
            let _ = args.item_stack.damage_item(1);
        }
        let lit = Block::from_registry_key(LIT_BLAZE_BURNER)
            .map_or(state, |block| block.default_state.id);
        args.world
            .set_block_state(args.position, lit, BlockFlags::NOTIFY_ALL);
        return BlockActionResult::SuccessServer;
    }

    let Some(burner) = burner else {
        return pass;
    };
    // A player forces a normal fuel onto a nearly full burner.
    if burner.try_insert(args.world, args.item_stack, true, false) {
        if !args.player.is_creative() {
            args.item_stack.decrement(1);
        }
        return BlockActionResult::SuccessServer;
    }
    pass
}

/// Create's `BlazeBurnerBlock`: holds a blaze, and burns what it is fed.
pub struct BlazeBurnerBlock;

impl BlockMetadata for BlazeBurnerBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[BLAZE_BURNER])
    }
}

impl BlockBehaviour for BlazeBurnerBlock {
    /// `getStateForPlacement`: a captured blaze smoulders, and the burner
    /// faces away from the player.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let held = Hand::from_packet_id(args.use_item_on.hand.0)
            .ok()
            .map_or_else(
                || args.player.inventory().held_item(),
                |hand| args.player.inventory().get_stack_in_hand(hand),
            );
        let blaze = if is_item(&held, EMPTY_BLAZE_BURNER) {
            "none"
        } else {
            "smouldering"
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                (
                    "facing",
                    direction_name(
                        args.player
                            .get_entity()
                            .get_horizontal_facing()
                            .to_block_direction()
                            .opposite(),
                    ),
                ),
                ("blaze", blaze),
            ],
        )
    }

    /// `onPlace`, and `newBlockEntity`: only a burner that holds a blaze has
    /// a block entity.
    fn placed(&self, args: PlacedArgs<'_>) {
        notify_basin_above(args.world, args.position);
        if heat_level(args.state_id).is_some_and(|level| level != HeatLevel::None)
            && args.world.get_block_entity(args.position).is_none()
        {
            args.world
                .add_block_entity(Arc::new(BlazeBurnerBlockEntity::new(*args.position)));
        }
    }

    fn use_with_item(&self, mut args: UseWithItemArgs<'_>) -> BlockActionResult {
        if args.player.is_spectator() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        burner_used(&mut args)
    }

    /// `getAnalogOutputSignal`: the heat level past the first.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(
            heat_level(args.state.id)
                .unwrap_or(HeatLevel::None)
                .index()
                .saturating_sub(1),
        )
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// Create's `LitBlazeBurnerBlock`: the empty burner lit with flint and steel,
/// which a shovel puts out and soul sand turns to soul flame.
pub struct LitBlazeBurnerBlock;

impl BlockMetadata for LitBlazeBurnerBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[LIT_BLAZE_BURNER])
    }
}

impl BlockBehaviour for LitBlazeBurnerBlock {
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if args.player.is_spectator() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if is_shovel(args.item_stack) {
            args.world.play_sound_fine(
                Sound::EntityGenericExtinguishFire,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                0.5,
                2.0,
            );
            if !args.player.is_creative() {
                let _ = args.item_stack.damage_item(1);
            }
            let unlit = Block::from_registry_key(BLAZE_BURNER)
                .map_or(args.block.default_state.id, |block| block.default_state.id);
            args.world
                .set_block_state(args.position, unlit, BlockFlags::NOTIFY_ALL);
            return BlockActionResult::SuccessServer;
        }
        let state = args.world.get_block_state_id(args.position);
        if mods::state_prop(state, "flame_type") == Some("regular")
            && matches!(args.item_stack.item.registry_key, "soul_sand" | "soul_soil")
        {
            args.world.play_sound_fine(
                Sound::BlockSoulSandPlace,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                rand::random::<f32>() * 0.4 + 0.8,
            );
            args.world.set_block_state(
                args.position,
                set_props(args.block, state, &[("flame_type", "soul")]),
                BlockFlags::NOTIFY_ALL,
            );
            return BlockActionResult::SuccessServer;
        }
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `getAnalogOutputSignal`: a regular flame is 1, a soul flame 2.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(u8::from(mods::state_prop(args.state.id, "flame_type") != Some("regular")) + 1)
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

/// `stack.getItem() instanceof ShovelItem`: a tool that digs dirt faster.
fn is_shovel(stack: &ItemStack) -> bool {
    stack.get_data_component::<ToolImpl>().is_some_and(|tool| {
        tool.rules
            .iter()
            .any(|rule| matches!(&rule.blocks, IDSet::Tag(tag) if tag == "minecraft:dirt"))
    })
}

/// Create's empty `BlazeBurnerBlockItem`: captures a blaze, from a spawner
/// that spawns one or from the blaze itself, into a burner with one.
pub struct EmptyBlazeBurnerItem;

impl ItemMetadata for EmptyBlazeBurnerItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[EMPTY_BLAZE_BURNER])
    }
}

impl ItemBehaviour for EmptyBlazeBurnerItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        let world = player.world();
        if block.name != "spawner" {
            return BlockActionResult::Pass;
        }
        let Some(entity) = world.get_block_entity(&location) else {
            return BlockActionResult::Pass;
        };
        let Some(spawner) = entity.as_any().downcast_ref::<MobSpawnerBlockEntity>() else {
            return BlockActionResult::Pass;
        };
        let Some(entity_type) = spawner.entity_type.load() else {
            return BlockActionResult::Pass;
        };
        if !mods::entity_has_tag(entity_type, CAPTURABLE_TAG) {
            return BlockActionResult::Pass;
        }
        capture_blaze(&world, location.to_centered_f64());
        give_burner_item(player, item);
        BlockActionResult::SuccessServer
    }

    fn use_on_entity(&self, item: &mut ItemStack, player: &Player, entity: Arc<dyn EntityBase>) {
        if !mods::entity_has_tag(entity.get_entity().entity_type, CAPTURABLE_TAG) {
            return;
        }
        capture_blaze(&player.world(), entity.get_entity().pos.load());
        give_burner_item(player, item);
        entity.get_entity().remove();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `spawnCaptureEffects`' sound.
fn capture_blaze(world: &Arc<World>, at: Vector3<f64>) {
    world.play_sound_fine(
        Sound::EntityGenericEat,
        SoundCategory::Blocks,
        &at,
        0.5,
        1.0,
    );
}

/// `giveBurnerItemTo`: the burner with the blaze takes the empty one's place.
fn give_burner_item(player: &Player, held: &mut ItemStack) {
    let Some(filled) = Item::from_registry_key(BLAZE_BURNER).map(|item| ItemStack::new(1, item))
    else {
        return;
    };
    if !player.is_creative() {
        held.decrement(1);
    }
    if held.is_empty() {
        *held = filled;
    } else {
        offer_or_drop_stack(player, filled);
    }
}

#[cfg(test)]
mod tests {
    use super::{HeatLevel, is_low};

    #[test]
    fn a_creative_fuel_steps_the_heat_past_fading() {
        for (from, to) in [
            (HeatLevel::None, HeatLevel::Smouldering),
            (HeatLevel::Smouldering, HeatLevel::Kindled),
            (HeatLevel::Fading, HeatLevel::Kindled),
            (HeatLevel::Kindled, HeatLevel::Seething),
            (HeatLevel::Seething, HeatLevel::Smouldering),
        ] {
            let mut next = from.next_active_level();
            if next == HeatLevel::Fading {
                next = next.next_active_level();
            }
            assert_eq!(next, to);
        }
    }

    #[test]
    fn a_normal_fuel_fades_below_an_eightieth_of_the_capacity() {
        assert!(!is_low(125));
        assert!(is_low(124));
        assert!(is_low(0));
    }
}
