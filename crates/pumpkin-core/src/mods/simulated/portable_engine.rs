//! Simulated's portable engines: sixteen colours of a block that burns
//! furnace fuel to turn the shaft on its face at 32 RPM, twice that
//! superheated, and eats a cake set in front of it.
//!
//! Ported from `S:content.blocks.portable_engine` (Create: Aeronautics'
//! Simulated, MIT licensed) on Create's `GeneratingKineticBlockEntity`.
//! `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::CakeLikeProperties;
use pumpkin_data::data_component_impl::UseRemainderImpl;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnPlaceArgs, PlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics::machines::burner::{burn_time, superheated_burn_time};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The engines' block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:portable_engine";

const ENGINES: [&str; 16] = [
    "simulated:white_portable_engine",
    "simulated:orange_portable_engine",
    "simulated:magenta_portable_engine",
    "simulated:light_blue_portable_engine",
    "simulated:yellow_portable_engine",
    "simulated:lime_portable_engine",
    "simulated:pink_portable_engine",
    "simulated:gray_portable_engine",
    "simulated:light_gray_portable_engine",
    "simulated:cyan_portable_engine",
    "simulated:purple_portable_engine",
    "simulated:blue_portable_engine",
    "simulated:brown_portable_engine",
    "simulated:green_portable_engine",
    "simulated:red_portable_engine",
    "simulated:black_portable_engine",
];

/// `PortableEngineBlock.BURN_TIME_THRESHOLD`: the burn time a step of the
/// analog output stands for.
const BURN_TIME_THRESHOLD: i32 = 10 * 20;
/// `BlockStressValues.setGeneratorSpeed(32)`, and the speed the tick sets.
const GENERATED_SPEED: f32 = 32.0;
/// `SimStress.setCapacity(64.0)`.
const CAPACITY: f32 = 64.0;
/// `PortableEngineBlockEntity.INFINITE_THRESHOLD`: a burn time of a month
/// counts as infinite.
const INFINITE_THRESHOLD: i32 = 20 * 3600 * 24 * 30;
/// `AllItems.CREATIVE_BLAZE_CAKE`.
const CREATIVE_BLAZE_CAKE: &str = "create:creative_blaze_cake";
/// The engine takes a bite of the cake in front of it this often, for
/// this much burn time.
const CAKE_PERIOD: i64 = 60;
const CAKE_BURN_TIME: i32 = 20 * 5;

/// The engine's colour by its block name.
fn colour_of(name: &str) -> Option<usize> {
    let path = name.strip_prefix("simulated:")?;
    let colour = path.strip_suffix("_portable_engine")?;
    crate::mods::aeronautics::envelope::COLOURS
        .iter()
        .position(|known| *known == colour)
}

/// The engine of `colour`: the envelopes' colour order, in `DyeColor`'s.
fn colour_index(colour: &str) -> usize {
    crate::mods::aeronautics::envelope::COLOURS
        .iter()
        .position(|known| *known == colour)
        .unwrap_or(0)
}

/// Whether `name` is one of the sixteen portable engines.
#[must_use]
pub(crate) fn is_engine(name: &str) -> bool {
    colour_of(name).is_some()
}

/// `PortableEngineBlock.analogPower`: the signal for a burn time.
fn analog_power(burn_time: i32) -> u8 {
    if burn_time > 0 {
        ((burn_time / BURN_TIME_THRESHOLD).min(14) + 1) as u8
    } else {
        0
    }
}

/// What the engine remembers.
#[derive(Clone)]
struct EngineData {
    burn_time: i32,
    super_heated: bool,
    generated_speed: f32,
    eating_cake: bool,
    fuel: ItemStack,
    /// The rotation direction scroll option: clockwise or counter-clockwise.
    direction: i32,
}

impl Default for EngineData {
    fn default() -> Self {
        Self {
            burn_time: 0,
            super_heated: false,
            generated_speed: 0.0,
            eating_cake: false,
            fuel: ItemStack::EMPTY.clone(),
            direction: 0,
        }
    }
}

/// Simulated's `PortableEngineBlockEntity`, a `GeneratingKineticBlockEntity`.
pub struct PortableEngineBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<EngineData>,
    /// `reActivateSource`.
    re_activate: AtomicBool,
}

impl PortableEngineBlockEntity {
    /// A fresh engine at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(EngineData::default()),
            re_activate: AtomicBool::new(false),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let engine = Self::new(position);
        let mut data = engine.lock();
        data.super_heated = nbt.get_bool("SuperHeated").unwrap_or(false);
        data.eating_cake = nbt.get_bool("EatingCake").unwrap_or(false);
        data.burn_time = nbt.get_int("BurnTime").unwrap_or(0);
        data.generated_speed = nbt.get_float("GeneratedSpeed").unwrap_or(0.0);
        data.direction = nbt.get_int("ScrollValue").unwrap_or(0);
        if let Some(inventory) = nbt.get_compound("Inventory")
            && let Some(item) = inventory.get_compound("item")
            && let Some(stack) = ItemStack::read_item_stack(item)
        {
            data.fuel = stack;
        }
        drop(data);
        *engine
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        engine
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EngineData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `updateGeneratedRotation`.
    fn update_generated_rotation(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            kinetics::update_generated_rotation(world, &entity);
        }
    }

    /// `isCurrentFuelInfinite`.
    const fn fuel_infinite(burn_time: i32) -> bool {
        burn_time >= INFINITE_THRESHOLD
    }

    /// `tick`, after the client's part and the virtual early return: the
    /// fuel burns, the next is taken, the state follows, and the cake in
    /// front of it is eaten.
    #[expect(clippy::too_many_lines)]
    fn burn(&self, world: &Arc<World>) {
        // The kinetic pass takes the engine's data after its kinetic cell;
        // nothing here may take them the other way round.
        let stalled = self.speed() == 0.0;
        let mut data = self.lock();
        let is_lit = data.burn_time > 0;
        let generated = Self::generated_speed(&data, world.get_block_state_id(&self.position));
        if generated != 0.0 && stalled {
            drop(data);
            self.update_generated_rotation(world);
            data = self.lock();
        }
        if data.burn_time > 0 && !Self::fuel_infinite(data.burn_time) {
            data.burn_time -= 1;
            // The analog output follows the burn time in steps.
            if analog_power(data.burn_time) != analog_power(data.burn_time + 1) {
                drop(data);
                world.update_neighbors(&self.position, None);
                data = self.lock();
            }
        }
        if data.burn_time <= 0 && !data.fuel.is_empty() {
            data.burn_time = burn_time(&data.fuel);
            data.super_heated = superheated_burn_time(&data.fuel) > 0;
            if data.burn_time > 0 {
                let remainder = data
                    .fuel
                    .get_data_component::<UseRemainderImpl>()
                    .and_then(|component| component.remainder.as_deref())
                    .and_then(pumpkin_data::item::Item::from_registry_key);
                if data.fuel.item_count == 1
                    && let Some(remainder) = remainder
                {
                    data.fuel = ItemStack::new(1, remainder);
                } else {
                    data.fuel.decrement(1);
                }
            }
        }
        if data.burn_time <= 0 {
            data.super_heated = false;
        }
        data.generated_speed = if is_lit { GENERATED_SPEED } else { 0.0 };
        let state = world.get_block_state_id(&self.position);
        let block = Block::from_state_id(state);
        let lit = mods::state_prop(state, "lit") == Some("true");
        if lit != is_lit {
            let next =
                with(block, state, "lit", if is_lit { "true" } else { "false" }).unwrap_or(state);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_LISTENERS);
            if is_lit {
                play_named_sound(
                    world,
                    "simulated:block.portable_engine.activate",
                    SoundCategory::Blocks,
                    &self.position.to_centered_f64(),
                    0.125 + rand::random::<f32>() * 0.125,
                    0.75 - rand::random::<f32>() * 0.25,
                    None,
                );
            }
            drop(data);
            self.update_generated_rotation(world);
            data = self.lock();
        }
        // The cake in front of it: a bite every `CAKE_PERIOD` ticks.
        let front = facing(state).map_or(self.position, |facing| {
            self.position.offset(facing.opposite().to_offset())
        });
        let eats_cake = world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age
            % CAKE_PERIOD
            == 0
            && world.get_block(&front).id == Block::CAKE.id;
        if data.eating_cake && !eats_cake {
            data.eating_cake = false;
            drop(data);
            self.sync(world);
            return;
        }
        if !eats_cake {
            return;
        }
        data.eating_cake = true;
        data.burn_time += CAKE_BURN_TIME;
        drop(data);
        let cake_state = world.get_block_state_id(&front);
        let mut cake = CakeLikeProperties::from_state_id(cake_state);
        if cake.bites < 6 {
            cake.bites += 1;
            world.set_block_state(
                &front,
                cake.to_state_id(&Block::CAKE),
                BlockFlags::NOTIFY_LISTENERS,
            );
        } else {
            world.set_block_state(&front, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
        }
        world.play_sound_fine(
            Sound::EntityGenericEat,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            1.0,
            1.0,
        );
        self.sync(world);
    }

    fn speed(&self) -> f32 {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .speed
    }

    /// `getGeneratedSpeed`: the speed by the direction option and the way
    /// the engine faces, doubled when superheated.
    fn generated_speed(data: &EngineData, state: BlockStateId) -> f32 {
        let Some(facing) = facing(state) else {
            return 0.0;
        };
        let sign = if data.direction > 0 { -1.0 } else { 1.0 };
        let speed = data.generated_speed * sign;
        // `convertToDirection`.
        let directed = if kinetics::blocks::along(facing) > 0 {
            speed
        } else {
            -speed
        };
        if data.super_heated {
            directed * 2.0
        } else {
            directed
        }
    }
}

impl KineticEntity for PortableEngineBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn is_generator(&self) -> bool {
        true
    }

    fn generated_speed(&self, world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        Self::generated_speed(&self.lock(), world.get_block_state_id(&self.position))
    }

    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        CAPACITY
    }

    fn request_reactivation(&self) {
        self.re_activate.store(true, Ordering::Relaxed);
    }

    fn take_reactivation(&self) -> bool {
        self.re_activate.swap(false, Ordering::Relaxed)
    }
}

impl BlockEntity for PortableEngineBlockEntity {
    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `GeneratingKineticBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        let reactivated = self.re_activate.load(Ordering::Relaxed);
        let attend = {
            let mut data = self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kinetics::blocks::count_down(&mut data, reactivated)
        };
        if attend {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        self.burn(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        let data = self.lock();
        nbt.put_int("ScrollValue", data.direction);
        nbt.put_bool("SuperHeated", data.super_heated);
        nbt.put_float("GeneratedSpeed", data.generated_speed);
        nbt.put_bool("EatingCake", data.eating_cake);
        let mut inventory = NbtCompound::new();
        inventory.put_int("index", 0);
        if !data.fuel.is_empty() {
            let mut item = NbtCompound::new();
            data.fuel.write_item_stack(&mut item);
            inventory.put_compound("item", item);
        }
        nbt.put_compound("Inventory", inventory);
        nbt.put_int("BurnTime", data.burn_time);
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

    /// `PortableEngineBlock.onRemove`: the fuel goes, unless another engine
    /// takes this one's place.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let new_block = Block::from_state_id(world.get_block_state_id(position));
        if colour_of(new_block.name).is_some() {
            return;
        }
        let fuel = self.lock().fuel.clone();
        if !fuel.is_empty() {
            world.drop_stack(position, fuel);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn engine_at(world: &World, position: &BlockPos) -> Option<Arc<PortableEngineBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// Simulated's `PortableEngineBlock`, a `HorizontalKineticBlock`.
pub struct PortableEngineBlock;

impl BlockMetadata for PortableEngineBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &ENGINES)
    }
}

impl BlockBehaviour for PortableEngineBlock {
    /// `getStateForPlacement`: the shaft faces a kinetic neighbour, unless
    /// the player sneaks; else the way the player looks, the other way when
    /// sneaking.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let sneaking = entity.is_sneaking();
        let facing = match kinetics::blocks::preferred_facing(args.world, args.position) {
            Some(preferred) if !sneaking => preferred,
            _ => {
                let looking = entity.get_horizontal_facing().to_block_direction();
                if sneaking {
                    looking.opposite()
                } else {
                    looking
                }
            }
        };
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing),
        )
        .unwrap_or(args.block.default_state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PortableEngineBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: a dye recolours, a creative blaze cake sets the burn
    /// infinite, anything else feeds the engine, one stack of it.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let Some(engine) = engine_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let current = engine.lock().fuel.clone();
        let held_empty = args.item_stack.is_empty();
        if current.is_empty() && held_empty {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let colour = crate::mods::aeronautics::envelope::dye_colour(args.item_stack);
        if let Some(colour) = colour {
            args.world.play_sound_fine(
                Sound::ItemDyeUse,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.1 - rand::random::<f32>() * 0.2,
            );
            if let Some(block) = Block::from_registry_key(ENGINES[colour_index(colour)]) {
                let props: Vec<(&str, &str)> =
                    mods::state_props(args.world.get_block_state_id(args.position))
                        .iter()
                        .map(|(key, value)| (*key, *value))
                        .collect();
                if let Some(state) = mods::state_with(block, &props) {
                    // The other colour is another block, and vanilla's chunk
                    // keeps the block entity on it: the fuel and the burn
                    // time cross over to the one placed here.
                    let kept = engine.lock().clone();
                    args.world
                        .set_block_state(args.position, state.id, BlockFlags::NOTIFY_ALL);
                    if let Some(recoloured) = engine_at(args.world, args.position) {
                        *recoloured.lock() = kept;
                        recoloured.update_generated_rotation(args.world);
                    }
                }
            }
            return BlockActionResult::SuccessServer;
        }
        if is_item(args.item_stack, CREATIVE_BLAZE_CAKE) {
            let mut data = engine.lock();
            if PortableEngineBlockEntity::fuel_infinite(data.burn_time) {
                if data.super_heated {
                    data.burn_time = 0;
                    data.super_heated = false;
                } else {
                    data.super_heated = true;
                }
            } else {
                data.burn_time = INFINITE_THRESHOLD;
            }
            drop(data);
            engine.sync(args.world);
            return BlockActionResult::SuccessServer;
        }
        if !held_empty && burn_time(args.item_stack) <= 0 {
            return BlockActionResult::Fail;
        }
        {
            let mut data = engine.lock();
            if current.is_empty() {
                data.fuel = args.item_stack.clone();
                *args.item_stack = ItemStack::EMPTY.clone();
            } else if args.item_stack.item.id == current.item.id
                && args.item_stack.are_items_and_components_equal(&current)
            {
                let target = (current.item_count + args.item_stack.item_count)
                    .min(current.get_max_stack_size());
                let transfer = (target - current.item_count).min(args.item_stack.item_count);
                if transfer == 0 {
                    return BlockActionResult::SuccessServer;
                }
                data.fuel.increment(transfer);
                args.item_stack.decrement(transfer);
            } else {
                data.fuel = ItemStack::EMPTY.clone();
                drop(data);
                let mut back = current;
                if !args.player.inventory.insert_stack_anywhere(&mut back) && !back.is_empty() {
                    args.world.drop_stack(args.position, back);
                }
                args.world.play_sound_fine(
                    Sound::EntityItemPickup,
                    SoundCategory::Players,
                    &args.position.to_centered_f64(),
                    0.2,
                    1.0 + rand::random::<f32>(),
                );
            }
        }
        engine.sync(args.world);
        BlockActionResult::SuccessServer
    }

    /// `ScrollOptionBehaviour.setValue`: the rotation direction option.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if let Some(engine) = engine_at(args.world, args.position) {
            engine.lock().direction = args.settings.value.clamp(0, 1);
            feedback_sound(args.world, args.position);
            engine.update_generated_rotation(args.world);
            engine.sync(args.world);
        }
    }

    /// `getAnalogOutputSignal`: the burn time in ten-second steps, 15 for
    /// an infinite fuel.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        let Some(engine) = engine_at(args.world, args.position) else {
            return Some(0);
        };
        let data = engine.lock();
        if PortableEngineBlockEntity::fuel_infinite(burn_time(&data.fuel))
            || PortableEngineBlockEntity::fuel_infinite(data.burn_time)
        {
            return Some(15);
        }
        Some(analog_power(data.burn_time))
    }
}
