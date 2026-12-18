//! Aeronautics' heaters: the hot air burner and the steam vent, block
//! entities that feed the balloon above them by the redstone signal reaching
//! them, and what they tell their clients of that balloon.
//!
//! Ported from `A:content.blocks.hot_air.hot_air_burner` and `.steam_vent`
//! (Create: Aeronautics for 1.21.1, MIT licensed), on Create's
//! `ScrollValueBehaviour`. `A:` is `dev.eriksonn.aeronautics`.

use std::any::Any;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::damage::DamageType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_sublevel::ClientBalloonInfo;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::{best_neighbor_signal, block_receives_redstone_power};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, OnEntityCollisionArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::aeronautics::balloon;
use crate::mods::aeronautics::{flag, with_props};
use crate::mods::create::fluids::tank;
use crate::mods::create::logistics::inventory::downcast_block_entity;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

/// The heaters' block entity types, as the clients name them.
pub const BURNER: &str = "aeronautics:adjustable_burner";
pub const VENT: &str = "aeronautics:steam_vent";

/// `AeroBlockConfigs.hotAirBurnerMaxHotAir`: what a burner feeds at full
/// signal, and the top of its scroll.
const BURNER_MAX_HOT_AIR: i32 = 500;
/// `AeroBlockConfigs.steamVentMaxHotAir`: the same for a steam vent.
const STEAM_VENT_MAX_HOT_AIR: i32 = 5000;

/// `setLazyTickRate(20)`: the balloon is looked for, and the client told
/// of it, this often.
const LAZY_TICK_RATE: u32 = 20;

/// Which heater a block entity is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Burner,
    Vent,
}

impl Kind {
    /// The top of its scroll.
    const fn max(self) -> i32 {
        match self {
            Self::Burner => BURNER_MAX_HOT_AIR,
            Self::Vent => STEAM_VENT_MAX_HOT_AIR,
        }
    }

    /// The bottom of its scroll: `between(5, 500)` and `between(50, 5000)`.
    const fn min(self) -> i32 {
        match self {
            Self::Burner => 5,
            Self::Vent => 50,
        }
    }

    /// `updateInterval`: the step of its value board.
    fn interval(self) -> i32 {
        ((self.max() - self.min() + 250) / 500 * 5).max(1)
    }

    /// The sound of the signal coming or going: a flame catching or going
    /// out, a vent opening or closing.
    fn signal_changed(self, world: &World, position: &BlockPos, before: u8, after: u8) {
        let at = position.to_centered_f64();
        let random: f32 = rand::random();
        match (self, before == 0, after == 0) {
            (Self::Burner, true, false) => world.play_sound_fine(
                Sound::EntityFireworkRocketBlast,
                SoundCategory::Blocks,
                &at,
                0.125 + random * 0.125,
                0.75 - random * 0.25,
            ),
            (Self::Burner, _, true) => world.play_sound_fine(
                Sound::EntityGenericExtinguishFire,
                SoundCategory::Blocks,
                &at,
                0.125 + random * 0.125,
                1.1 - random * 0.2,
            ),
            (Self::Vent, true, false) => play_named_sound(
                world,
                "aeronautics:steam_vent_open",
                SoundCategory::Blocks,
                &at,
                0.25,
                1.1 - random * 0.2,
                None,
            ),
            (Self::Vent, _, true) => play_named_sound(
                world,
                "aeronautics:steam_vent_close",
                SoundCategory::Blocks,
                &at,
                0.5,
                0.7 - random * 0.2,
                None,
            ),
            _ => {}
        }
    }
}

/// What a heater keeps, and what its client is told.
#[derive(Default)]
struct HeaterData {
    powered: bool,
    signal_strength: u8,
    raw_signal_strength: u8,
    scroll: i32,
    /// `castPosition`: the cell the balloon is filled from.
    cast: Option<BlockPos>,
    /// The balloon as last looked for; `None` when the heater feeds none.
    balloon: Option<ClientBalloonInfo>,
    /// The output last given to the balloon.
    output: Option<f32>,
}

/// `getGasOutput`: the scroll value by the signal over fifteen, and by the
/// boiler's efficiency for a vent.
fn gas_output(kind: Kind, data: &HeaterData, efficiency: f32) -> f32 {
    let scroll = data.scroll.clamp(kind.min(), kind.max());
    scroll as f32 * efficiency * f32::from(data.signal_strength) / 15.0
}

/// `canOutputGas`: a vent with a boiler, either with a signal.
fn can_output(kind: Kind, data: &HeaterData, efficiency: f32) -> bool {
    data.signal_strength > 0
        && match kind {
            Kind::Burner => true,
            Kind::Vent => efficiency > 0.0,
        }
}

/// `ClientBalloonInfo.writeToNBT`: what the client predicts the fill by.
fn write_balloon(nbt: &mut NbtCompound, balloon: &ClientBalloonInfo) {
    nbt.put_int("Volume", balloon.capacity as i32);
    nbt.put_double("Filled", f64::from(balloon.fill));
    nbt.put_double("Target", f64::from(balloon.target));
    nbt.put_double("Delta", f64::from(balloon.delta));
    nbt.put_double("Lift", f64::from(balloon.lift));
    nbt.put_double("CenterX", f64::from(balloon.centre[0]));
    nbt.put_double("CenterY", f64::from(balloon.centre[1]));
    nbt.put_double("CenterZ", f64::from(balloon.centre[2]));
}

/// The half of a heater both kinds share: the signal, the output reaching
/// the balloon, and the lazy tick that finds the balloon.
struct Heater {
    kind: Kind,
    position: BlockPos,
    data: Mutex<HeaterData>,
    ticks: AtomicU32,
    /// The balloon is looked for at once, not a lazy tick later.
    fresh: AtomicBool,
}

impl Heater {
    fn new(kind: Kind, position: BlockPos) -> Self {
        Self {
            kind,
            position,
            data: Mutex::new(HeaterData {
                scroll: kind.max(),
                ..HeaterData::default()
            }),
            ticks: AtomicU32::new(0),
            fresh: AtomicBool::new(true),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HeaterData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `setValue`: the scroll value, when it changes.
    fn set_scroll(&self, value: i32) -> bool {
        let mut data = self.lock();
        if data.scroll == value {
            return false;
        }
        data.scroll = value;
        true
    }

    /// Tells the clients what the heater is now.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// A tick of the block entity: the signal, then what the balloon is fed.
    /// `efficiency` is the boiler's, 1 for a burner.
    fn tick(&self, world: &Arc<World>, efficiency: f32) {
        let ticks = self.ticks.fetch_add(1, Ordering::Relaxed) + 1;
        let signal = best_neighbor_signal(world, &self.position);
        let mut data = self.lock();
        if signal != data.signal_strength {
            let before = data.signal_strength;
            data.signal_strength = signal;
            data.powered = block_receives_redstone_power(world, &self.position);
            self.kind
                .signal_changed(world, &self.position, before, signal);
            drop(data);
            self.sync(world);
            data = self.lock();
        }
        let output = gas_output(self.kind, &data, efficiency);
        if data.output != Some(output) {
            data.output = Some(output);
            drop(data);
            world.feed_heater(&self.position, output);
            data = self.lock();
        }
        if self.fresh.swap(false, Ordering::Relaxed) || ticks.is_multiple_of(LAZY_TICK_RATE) {
            self.tick_balloon_logic(world, &mut data, efficiency);
            let fed = can_output(self.kind, &data, efficiency);
            drop(data);
            // A burner always tells its client, a vent only while it feeds.
            if fed || self.kind == Kind::Burner {
                self.sync(world);
            }
        }
    }

    /// `BlockEntityLiftingGasProvider.tickBalloonLogic`: the cast is found
    /// again, and the heater joins the balloon there, on a sub-level or in
    /// the world, or leaves the one it had.
    fn tick_balloon_logic(&self, world: &Arc<World>, data: &mut HeaterData, efficiency: f32) {
        let cast = balloon::cast_position(world, &self.position);
        data.cast = cast;
        let Some(cast) = cast.filter(|_| can_output(self.kind, data, efficiency)) else {
            if data.balloon.take().is_some() {
                world
                    .balloons
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .leave(&self.position);
            }
            return;
        };
        data.balloon = world.balloon_info_at(&cast).or_else(|| {
            world
                .balloons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join(
                    world,
                    self.position,
                    cast,
                    gas_output(self.kind, data, efficiency),
                )
        });
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        match self.kind {
            Kind::Burner => {
                nbt.put_bool("IsPowered", data.powered);
                nbt.put_int("SignalStrength", i32::from(data.signal_strength));
            }
            Kind::Vent => {
                nbt.put_int("SignalStrength", i32::from(data.signal_strength));
                nbt.put_int("RawSignalStrength", i32::from(data.raw_signal_strength));
            }
        }
        // `ScrollValueBehaviour.write`.
        nbt.put_int("ScrollValue", data.scroll);
    }

    fn client_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        if let Some(balloon) = &self.lock().balloon {
            write_balloon(&mut nbt, balloon);
        }
        nbt
    }

    fn read_into(&self, nbt: &NbtCompound) {
        let mut data = self.lock();
        data.signal_strength = nbt.get_int("SignalStrength").unwrap_or(0).clamp(0, 15) as u8;
        data.raw_signal_strength = nbt.get_int("RawSignalStrength").unwrap_or(0).clamp(0, 15) as u8;
        data.powered = nbt.get_bool("IsPowered").unwrap_or(false);
        if let Some(scroll) = nbt.get_int("ScrollValue") {
            data.scroll = scroll.clamp(self.kind.min(), self.kind.max());
        }
    }
}

/// `setValueSettings`: the scroll value in the board's steps; whether it
/// changed, with the feedback played when it did.
fn set_scroll_from_settings(heater: &Heater, args: &SetValueSettingsArgs<'_>) -> bool {
    let value =
        (args.settings.value * heater.kind.interval()).clamp(heater.kind.min(), heater.kind.max());
    if heater.set_scroll(value) {
        feedback_sound(args.world, args.position);
        heater.sync(args.world);
        true
    } else {
        false
    }
}

const fn flag_name(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Whether `stack` is in the item tag `tag`: the profile's for a mod's
/// tag, the generated one for vanilla's.
pub(in crate::mods) fn item_in_tag(stack: &ItemStack, tag: &str) -> bool {
    mods::item_has_tag(stack.item, tag)
        || pumpkin_data::tag::get_tag_ids(pumpkin_data::tag::RegistryKey::Item, tag)
            .is_some_and(|ids| ids.contains(&stack.item.id))
}

// ---------------------------------------------------------------------------
// Hot air burner
// ---------------------------------------------------------------------------

/// Aeronautics' `HotAirBurnerBlock` (`aeronautics:adjustable_burner`).
pub struct AdjustableBurnerBlock;

impl BlockMetadata for AdjustableBurnerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("aeronautics", &[BURNER])
    }
}

impl BlockBehaviour for AdjustableBurnerBlock {
    /// `getStateForPlacement`: powered as its neighbours have it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        with_props(
            args.block,
            args.block.default_state.id,
            &[(
                "powered",
                flag_name(block_receives_redstone_power(args.world, args.position)),
            )],
        )
    }

    /// `neighborChanged`: `POWERED` follows the neighbours, and the block
    /// entity hears of the signal on its next tick.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        set_powered(args.world, args.block, args.position);
    }

    /// `invalidate`: the heater leaves its balloon.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        args.world
            .balloons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .leave(args.position);
    }

    /// `useItemOn`: a fire block turns the flame to fire, a soul fire block
    /// to soul fire.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let variant = if item_in_tag(args.item_stack, "aeronautics:burner_fire") {
            Some(("fire", Sound::BlockNetherrackPlace))
        } else if item_in_tag(args.item_stack, "minecraft:soul_fire_base_blocks") {
            Some(("soulful", Sound::BlockSoulSandPlace))
        } else {
            None
        };
        if let Some((variant, sound)) = variant {
            let state = args.world.get_block_state_id(args.position);
            if mods::state_prop(state, "variant") == Some(variant) {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            let next = with_props(args.block, state, &[("variant", variant)]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            args.world.play_sound_fine(
                sound,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            return BlockActionResult::SuccessServer;
        }
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `entityInside`: what stands in the flame of a powered burner burns,
    /// by the signal.
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        if !flag(args.state.id, "powered") {
            return;
        }
        let Some(living) = args.entity.get_living_entity() else {
            return;
        };
        if living.entity.is_fire_immune() {
            return;
        }
        // The flame: a box of 10/16 about the burner's centre, a quarter up.
        let centre = args.position.to_centered_f64();
        let half = 10.0 / 16.0;
        let bounds = living.entity.bounding_box.load();
        let overlaps = bounds.min.x < centre.x + half
            && bounds.max.x > centre.x - half
            && bounds.min.y < centre.y + 0.25 + half
            && bounds.max.y > centre.y + 0.25 - half
            && bounds.min.z < centre.z + half
            && bounds.max.z > centre.z - half;
        if !overlaps {
            return;
        }
        let signal = burner_at(args.world, args.position)
            .map_or(0, |burner| burner.heater.lock().signal_strength);
        living.damage(args.entity, f32::from(signal) / 7.5, DamageType::IN_FIRE);
    }

    /// `setValueSettings`: how much gas the burner feeds at full signal.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if let Some(burner) = burner_at(args.world, args.position) {
            set_scroll_from_settings(&burner.heater, &args);
        }
    }
}

/// `POWERED` follows the neighbours' signal, as `neighborChanged` has it.
fn set_powered(world: &Arc<World>, block: &Block, position: &BlockPos) {
    let state = world.get_block_state_id(position);
    let powered = block_receives_redstone_power(world, position);
    if flag(state, "powered") == powered {
        return;
    }
    let next = with_props(block, state, &[("powered", flag_name(powered))]);
    world.set_block_state(position, next, BlockFlags::NOTIFY_ALL);
}

fn burner_at(world: &World, position: &BlockPos) -> Option<Arc<AdjustableBurnerBlockEntity>> {
    downcast_block_entity(&world.get_block_entity(position)?)
}

/// Aeronautics' `HotAirBurnerBlockEntity`.
pub struct AdjustableBurnerBlockEntity {
    heater: Heater,
}

impl AdjustableBurnerBlockEntity {
    /// A fresh burner at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            heater: Heater::new(Kind::Burner, position),
        }
    }
}

impl BlockEntity for AdjustableBurnerBlockEntity {
    fn resource_location(&self) -> &'static str {
        BURNER
    }

    fn get_position(&self) -> BlockPos {
        self.heater.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.heater.tick(world, 1.0);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.heater.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let burner = Self::new(position);
        burner.heater.read_into(nbt);
        burner
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        Some(self.heater.client_nbt())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Steam vent
// ---------------------------------------------------------------------------

/// Aeronautics' `SteamVentBlock` (`aeronautics:steam_vent`).
pub struct SteamVentBlock;

impl BlockMetadata for SteamVentBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("aeronautics", &[VENT])
    }
}

impl BlockBehaviour for SteamVentBlock {
    /// `canSurvive`: `SteamEngineBlock.canAttach(level, pos, DOWN)`, a
    /// fluid tank below.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let below = args.position.down();
        matches!(
            world.get_block(&below).name,
            tank::FLUID_TANK | tank::CREATIVE_FLUID_TANK
        )
    }

    /// `getStateForPlacement`: powered as its neighbours have it, wet where
    /// water was, and facing the way the player looks, away from it when
    /// sneaking.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        if args.player.get_entity().is_sneaking() {
            facing = facing.opposite();
        }
        with_props(
            args.block,
            args.block.default_state.id,
            &[
                (
                    "powered",
                    flag_name(block_receives_redstone_power(args.world, args.position)),
                ),
                ("waterlogged", flag_name(args.replacing.water_source())),
                (
                    "facing",
                    crate::mods::simulated::directional_axis::direction_name(facing),
                ),
            ],
        )
    }

    /// `onPlace`: the boiler below hears of the vent, and the vent of its
    /// neighbours.
    fn placed(&self, args: PlacedArgs<'_>) {
        notify_boiler(args.world, args.position);
        if let Some(vent) = vent_at(args.world, args.position) {
            vent.update_raw_signal(args.world);
            vent.signal_sync(args.world);
        }
    }

    /// `onRemove`: the vent is gone from the balloon and its neighbours'
    /// signals, and the boiler below hears of it.
    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id == args.block.id {
            return;
        }
        args.world
            .balloons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .leave(args.position);
        if let Some(vent) = vent_at(args.world, args.position) {
            vent.heater.lock().raw_signal_strength = 0;
        }
        for direction in BlockDirection::all() {
            if let Some(neighbour) =
                vent_at(args.world, &args.position.offset(direction.to_offset()))
            {
                neighbour.signal_sync(args.world);
            }
        }
        notify_boiler(args.world, args.position);
    }

    /// `neighborChanged`: `updateRawSignal`.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(vent) = vent_at(args.world, args.position) {
            vent.update_raw_signal(args.world);
            vent.signal_sync(args.world);
        }
    }

    /// `useItemOn`: a golden sheet makes the vent golden, an iron sheet
    /// iron.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let variant = if item_in_tag(args.item_stack, "aeronautics:gold_sheet") {
            Some("gold")
        } else if item_in_tag(args.item_stack, "aeronautics:iron_sheet") {
            Some("iron")
        } else {
            None
        };
        if let Some(variant) = variant {
            let state = args.world.get_block_state_id(args.position);
            if mods::state_prop(state, "variant") == Some(variant) {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            let next = with_props(args.block, state, &[("variant", variant)]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            args.world.play_sound_fine(
                Sound::BlockCopperPlace,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            return BlockActionResult::SuccessServer;
        }
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `setValueSettings`: how much gas the vent feeds at full signal.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if let Some(vent) = vent_at(args.world, args.position) {
            set_scroll_from_settings(&vent.heater, &args);
        }
    }
}

/// `FluidTankBlock.updateBoilerState` for the tank under `position`.
fn notify_boiler(world: &Arc<World>, position: &BlockPos) {
    if let Some(t) = tank::tank_at(world, &position.down()) {
        t.notify_boiler_changed(world);
    }
}

fn vent_at(world: &World, position: &BlockPos) -> Option<Arc<SteamVentBlockEntity>> {
    downcast_block_entity(&world.get_block_entity(position)?)
}

/// Aeronautics' `SteamVentBlockEntity`.
pub struct SteamVentBlockEntity {
    heater: Heater,
}

impl SteamVentBlockEntity {
    /// A fresh vent at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            heater: Heater::new(Kind::Vent, position),
        }
    }

    /// The boiler's efficiency under the vent: `BoilerData.getEngineEfficiency`
    /// of the tank below, clamped.
    fn efficiency(&self, world: &Arc<World>) -> f32 {
        tank::tank_at(world, &self.heater.position.down())
            .map_or(0.0, |tank| tank.boiler_status(world).2.clamp(0.0, 1.0))
    }

    /// `updateRawSignal`: the best signal its neighbours give, and `POWERED`
    /// with it; whether it changed.
    fn update_raw_signal(&self, world: &Arc<World>) -> bool {
        let signal = best_neighbor_signal(world, &self.heater.position);
        let mut data = self.heater.lock();
        if signal == data.raw_signal_strength {
            return false;
        }
        let state = world.get_block_state_id(&self.heater.position);
        let powered = flag(state, "powered");
        let wanted = if signal > 0 && data.raw_signal_strength == 0 {
            true
        } else if signal == 0 && data.raw_signal_strength > 0 {
            false
        } else {
            powered
        };
        data.raw_signal_strength = signal;
        if wanted != powered {
            drop(data);
            let block = Block::from_state_id(state);
            let next = with_props(block, state, &[("powered", flag_name(wanted))]);
            world.set_block_state(&self.heater.position, next, BlockFlags::NOTIFY_ALL);
        }
        true
    }

    /// `signalSync`: the vents on the tank below share the strongest raw
    /// signal among them.
    fn signal_sync(&self, world: &Arc<World>) {
        let Some(source) = tank::tank_at(world, &self.heater.position.down()) else {
            return;
        };
        let controller_pos = source.controller_pos();
        let Some(controller) = tank::tank_at(world, &controller_pos) else {
            return;
        };
        let width = controller.width();
        let in_bounds = |pos: &BlockPos| {
            pos.0.x >= controller_pos.0.x
                && pos.0.x < controller_pos.0.x + width
                && pos.0.z >= controller_pos.0.z
                && pos.0.z < controller_pos.0.z + width
        };
        // `searchSignalSync`: the vents next to this one, within the tank's
        // footprint.
        let mut visited = HashSet::from([self.heater.position]);
        let mut stack = vec![self.heater.position];
        let mut vents: Vec<Arc<Self>> = Vec::new();
        if let Some(me) = vent_at(world, &self.heater.position) {
            vents.push(me);
        }
        let mut max_raw = self.heater.lock().raw_signal_strength;
        while let Some(position) = stack.pop() {
            for direction in BlockDirection::all()
                .into_iter()
                .filter(BlockDirection::is_horizontal)
            {
                let next = position.offset(direction.to_offset());
                if !in_bounds(&next) || !visited.insert(next) {
                    continue;
                }
                if let Some(vent) = vent_at(world, &next) {
                    max_raw = max_raw.max(vent.heater.lock().raw_signal_strength);
                    vents.push(vent);
                    stack.push(next);
                }
            }
        }
        for vent in vents {
            vent.update_signal(world, max_raw);
        }
    }

    /// `updateSignal`: the signal the vents share, with the vent's sound
    /// when it comes or goes.
    fn update_signal(&self, world: &Arc<World>, signal: u8) {
        let mut data = self.heater.lock();
        if data.signal_strength == signal {
            return;
        }
        let before = data.signal_strength;
        data.signal_strength = signal;
        drop(data);
        self.heater
            .kind
            .signal_changed(world, &self.heater.position, before, signal);
        self.heater.sync(world);
    }
}

impl BlockEntity for SteamVentBlockEntity {
    fn resource_location(&self) -> &'static str {
        VENT
    }

    fn get_position(&self) -> BlockPos {
        self.heater.position
    }

    fn tick(&self, world: &Arc<World>) {
        // The vent on its own, then the vents it shares a boiler with.
        self.update_raw_signal(world);
        let efficiency = self.efficiency(world);
        self.heater.tick(world, efficiency);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.heater.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let vent = Self::new(position);
        vent.heater.read_into(nbt);
        vent
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        Some(self.heater.client_nbt())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
