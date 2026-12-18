//! Aeronautics' levitite blend: the fluid levitite grows from, and the
//! crystallization a catalyzer next to it starts, which spreads through
//! the blend.
//!
//! Ported from `A:api.levitite_blend_crystallization` and
//! `A:content.blocks.levitite` (Create: Aeronautics for 1.21.1, MIT
//! licensed). The blend is a fluid in Aeronautics; here it is a source
//! block, as Create's honey is.

use std::any::Any;
use std::sync::Arc;

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, mods};
use pumpkin_util::GameMode;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::player::Player;
use crate::item::registry::ItemRegistry;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::glue::play_named_sound;
use crate::mods::packets::read_block_pos;
use crate::server::Server;
use crate::world::World;

/// The blend's block, and the bucket of it, as the clients name them.
pub const BLEND: &str = "aeronautics:levitite_blend";
pub const BLEND_BUCKET: &str = "aeronautics:levitite_blend_bucket";
/// The blend's fluid, as Create's tanks name it.
pub const BLEND_FLUID: &str = "aeronautics:levitite_blend";
/// What the blend grows into.
pub const LEVITITE: &str = "aeronautics:levitite";
pub const PEARLESCENT_LEVITITE: &str = "aeronautics:pearlescent_levitite";
/// `A:LevititeCatalystCrystallizationPacket` (`aeronautics:levitite_blend_crystallize`).
pub const CRYSTALLIZE: &str = "aeronautics:levitite_blend_crystallize";

/// `CrystalPropagationContext.getNewAge`: the ticks before a blend tries
/// to crystallize, at random.
const NEW_AGE: std::ops::Range<i32> = 10..40;
/// `BaseFlowingFluid.Properties.tickRate(25)`: how often the blend ticks.
const BLEND_TICK_RATE: u8 = 25;

/// Which levitite a blend grows into, and what starts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// `LevititeCrystalPropagationContext`: levitite, from a fire.
    Standard,
    /// `LevititeSoulCrystalPropagationContext`: pearlescent levitite, from a
    /// soul fire.
    Soul,
}

impl Context {
    /// The block the blend becomes.
    const fn crystal(self) -> &'static str {
        match self {
            Self::Standard => LEVITITE,
            Self::Soul => PEARLESCENT_LEVITITE,
        }
    }

    /// The particle of its flame.
    const fn flame(self) -> Particle {
        match self {
            Self::Standard => Particle::Flame,
            Self::Soul => Particle::SoulFireFlame,
        }
    }

    /// `shouldCrystallize`: how many failed attempts make a try certain,
    /// for a dormant blend.
    const fn attempts(dormant: bool) -> f32 {
        if dormant { 10.0 } else { 5.0 }
    }
}

/// `LevititeBlendHelper.getContextFromBlock`: the crystallization the block
/// at `position` starts, if any.
#[must_use]
pub fn context_at(world: &World, position: &BlockPos) -> Option<Context> {
    let (block, state) = world.get_block_and_state(position);
    let state = state.id;
    if block.name == "create:blaze_burner" {
        // `HeatLevel.isAtLeast(SMOULDERING)`.
        return crate::mods::create::kinetics::machines::burner::heat_level(state)
            .filter(|level| *level != pumpkin_data::mods::HeatLevel::None)
            .map(|_| Context::Standard);
    }
    if block.name == "create:lit_blaze_burner" {
        return Some(if mods::state_prop(state, "flame_type") == Some("soul") {
            Context::Soul
        } else {
            Context::Standard
        });
    }
    if mods::state_prop(state, "lit") == Some("false") {
        return None;
    }
    if mods::block_has_tag(block, "aeronautics:levitite_catalyzer") {
        return Some(Context::Standard);
    }
    if mods::block_has_tag(block, "aeronautics:levitite_soul_catalyzer") {
        return Some(Context::Soul);
    }
    None
}

/// `LevititeCrystalPropagationContext.getRandomContext`: the crystallization
/// a blend next to `position` starts, by the catalyzers around `position`.
fn context_for_spread(world: &World, position: &BlockPos, own: Context) -> Context {
    let mut weights = [0; 2];
    for direction in BlockDirection::all() {
        let (block, _) = world.get_block_and_state(&position.offset(direction.to_offset()));
        if mods::block_has_tag(block, "aeronautics:levitite_adjacent_catalyzer") {
            weights[0] += 1;
        }
        if mods::block_has_tag(block, "aeronautics:levitite_adjacent_soul_catalyzer") {
            weights[1] += 1;
        }
    }
    let sum = weights[0] + weights[1];
    if sum == 0 {
        return own;
    }
    if weights[0] > 0 && (weights[1] == 0 || rand::random_range(0..sum) < weights[0]) {
        Context::Standard
    } else {
        Context::Soul
    }
}

/// A blend on its way to crystallize: `LevititeBlendTicker`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ticker {
    position: BlockPos,
    age: i32,
    attempts: i32,
    /// A blend that found its catalyzer by itself loses it if the
    /// catalyzer goes.
    requires_catalyst: bool,
    dormant: bool,
    context: Context,
}

/// `LevititeCrystallizerManager`: the blends crystallizing in a world.
#[derive(Default)]
pub struct Crystallizer {
    tickers: Vec<Ticker>,
    queued: Vec<Ticker>,
}

impl Crystallizer {
    /// `LevititeCrystallizerManager.tick`.
    fn tick(&mut self, world: &Arc<World>) {
        let mut kept = Vec::new();
        let mut spread = Vec::new();
        for mut ticker in self.tickers.drain(..) {
            if !world
                .level
                .is_chunk_loaded(&ticker.position.chunk_position())
            {
                continue;
            }
            if let Some(next) = Self::tick_one(world, &mut ticker) {
                spread.extend(next);
            } else {
                kept.push(ticker);
            }
        }
        self.tickers = kept;
        self.queued.extend(spread);
        // `addQueued`: a blend already crystallizing is left alone.
        let taken: Vec<BlockPos> = self.tickers.iter().map(|t| t.position).collect();
        for ticker in std::mem::take(&mut self.queued) {
            if taken.contains(&ticker.position) {
                continue;
            }
            Self::on_initialize(world, &ticker);
            self.tickers.push(ticker);
        }
    }

    /// `LevititeBlendTicker.tick`: the tickers the blend's crystallization
    /// starts when it is done, or `None` while it goes on.
    fn tick_one(world: &Arc<World>, ticker: &mut Ticker) -> Option<Vec<Ticker>> {
        if ticker.age > 0 {
            if ticker.requires_catalyst
                && !BlockDirection::all().into_iter().any(|direction| {
                    context_at(world, &ticker.position.offset(direction.to_offset()))
                        == Some(ticker.context)
                })
            {
                return Some(Vec::new());
            }
            ticker.age -= 1;
            return None;
        }
        if !is_blend(world, &ticker.position) {
            return Some(Vec::new());
        }
        let chance = ticker.attempts as f32 / Context::attempts(ticker.dormant);
        if rand::random::<f32>() < chance {
            return Some(crystallize(world, ticker.position, ticker.context));
        }
        // `onCrystallizationFail`
        smoke(world, ticker.position, 15);
        ticker.age = rand::random_range(NEW_AGE);
        ticker.attempts += 1;
        None
    }

    /// `onCrystallizationInitialize`
    fn on_initialize(world: &Arc<World>, ticker: &Ticker) {
        let at = ticker.position.to_centered_f64();
        world.play_sound_fine(
            Sound::EntityGenericExtinguishFire,
            SoundCategory::Blocks,
            &at,
            0.2,
            1.5,
        );
        if !ticker.dormant {
            world.spawn_particles(ticker.context.flame(), at, 20, offset(0.3), 0.0);
        }
        smoke(world, ticker.position, 15);
    }

    /// `addTicker`
    fn queue(&mut self, ticker: Ticker) {
        self.queued.push(ticker);
    }
}

const fn offset(half: f32) -> Vector3<f32> {
    Vector3::new(half, half, half)
}

/// `LevititeBlendHelper.spawnParticles` of smoke.
fn smoke(world: &Arc<World>, position: BlockPos, count: u32) {
    world.spawn_particles(
        Particle::Smoke,
        position.to_centered_f64(),
        count,
        offset(0.3),
        0.0,
    );
}

/// Whether the block at `position` is the blend.
fn is_blend(world: &World, position: &BlockPos) -> bool {
    world.get_block(position).name == BLEND
}

/// `LevititeBlendHelper.crystallizeLevititeBlend`: the blend becomes
/// levitite, and the blend next to it starts crystallizing too; those
/// tickers come back for the caller to queue.
fn crystallize(world: &Arc<World>, position: BlockPos, context: Context) -> Vec<Ticker> {
    // `onDefaultCrystallize`
    if let Some(crystal) = Block::from_registry_key(context.crystal()) {
        world.set_block_state(&position, crystal.default_state.id, BlockFlags::NOTIFY_ALL);
    }
    // `breakBlocksOnCrystallize`: a block the crystal grows into breaks,
    // unless more blend touches it.
    for direction in BlockDirection::all() {
        let neighbour = position.offset(direction.to_offset());
        let (block, _) = world.get_block_and_state(&neighbour);
        if !mods::block_has_tag(block, "aeronautics:levitite_breakable") {
            continue;
        }
        let touches_blend = BlockDirection::all()
            .into_iter()
            .any(|side| is_blend(world, &neighbour.offset(side.to_offset())));
        if !touches_blend {
            let state = world.get_block_state_id(&neighbour);
            world.break_block(
                &neighbour,
                None,
                BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
            );
            world.block_particles(state, neighbour.to_centered_f64(), 20);
        }
    }
    play_named_sound(
        world,
        "aeronautics:levitite_blend_crystallize",
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        1.0,
        1.0,
        None,
    );
    let at = position.to_centered_f64();
    world.spawn_particles(context.flame(), at, 30, offset(0.3), 0.0);
    // `updateSurroundingLevititeBlend`
    let mut queued = Vec::new();
    for direction in BlockDirection::all() {
        let neighbour = position.offset(direction.to_offset());
        if is_blend(world, &neighbour) {
            queued.push(Ticker {
                position: neighbour,
                age: rand::random_range(NEW_AGE),
                attempts: 0,
                requires_catalyst: false,
                dormant: false,
                context: context_for_spread(world, &neighbour, context),
            });
        }
    }
    queued
}

/// `LevititeBlendHelper.checkSurroundingSources`: a blend next to a
/// catalyzer starts crystallizing, dormant until its first try.
fn check_surrounding_sources(world: &Arc<World>, position: &BlockPos) {
    if !is_blend(world, position) {
        return;
    }
    let Some(context) = BlockDirection::all()
        .into_iter()
        .find_map(|direction| context_at(world, &position.offset(direction.to_offset())))
    else {
        return;
    };
    let mut crystallizer = world
        .levitite
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if crystallizer
        .tickers
        .iter()
        .any(|ticker| ticker.position == *position)
        || crystallizer
            .queued
            .iter()
            .any(|ticker| ticker.position == *position)
    {
        return;
    }
    crystallizer.queue(Ticker {
        position: *position,
        age: rand::random_range(NEW_AGE),
        attempts: 0,
        requires_catalyst: true,
        dormant: true,
        context,
    });
}

/// `LevititeCrystallizerManager.tick`, every tick.
pub fn tick_world(world: &Arc<World>) {
    world
        .levitite
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .tick(world);
}

/// `LevititeCatalystCrystallizationPacket.handle`: the player used a
/// catalyzer on the blend at the packet's position.
pub fn crystallize_from_item(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_block_pos(data, 0) else {
        return;
    };
    let Some(&main) = data.get(8) else {
        return;
    };
    let hand = if main != 0 { Hand::Right } else { Hand::Left };
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position()) || !is_blend(&world, &position) {
        return;
    }
    let stack = player.inventory.get_stack_in_hand(hand);
    let soul = mods::item_has_tag(stack.item, "aeronautics:levitite_soul_catalyzer");
    if !(soul || mods::item_has_tag(stack.item, "aeronautics:levitite_catalyzer")) {
        return;
    }
    // The catalyzer is spent, unless it is one that lasts.
    if !mods::item_has_tag(stack.item, "aeronautics:levitite_catalyzer_no_consume") {
        let slot = match hand {
            Hand::Right => EquipmentSlot::MAIN_HAND,
            Hand::Left => EquipmentSlot::OFF_HAND,
        };
        if stack.is_damageable() {
            player.damage_item_in_slot(&slot, 1);
        } else if stack.is_stackable() && player.gamemode.load() != GameMode::Creative {
            let mut stack = stack;
            stack.decrement(1);
            player.inventory.set_stack_in_hand(hand, stack);
        }
    }
    player.swing_hand(hand, false);
    let context = if soul {
        Context::Soul
    } else {
        Context::Standard
    };
    world
        .levitite
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .queue(Ticker {
            position,
            age: 0,
            attempts: 0,
            requires_catalyst: false,
            dormant: false,
            context: context_for_spread(&world, &position, context),
        });
}

/// The blend as it lies in the world: a source block that crystallizes
/// next to a catalyzer.
pub struct LevititeBlendBlock;

impl BlockMetadata for LevititeBlendBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("aeronautics", &[BLEND])
    }
}

impl BlockBehaviour for LevititeBlendBlock {
    /// The blend is a fluid in Aeronautics, ticking every `tickRate`
    /// ticks; the block ticks the same way and looks for a catalyzer.
    fn placed(&self, args: PlacedArgs<'_>) {
        check_surrounding_sources(args.world, args.position);
        args.world.schedule_block_tick(
            args.block,
            *args.position,
            BLEND_TICK_RATE,
            TickPriority::Normal,
        );
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        check_surrounding_sources(args.world, args.position);
    }

    /// `LevititeBlendNeoForge.tick`: `levititeBlendTick`, then the next tick.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        check_surrounding_sources(args.world, args.position);
        if is_blend(args.world, args.position) {
            args.world.schedule_block_tick(
                args.block,
                *args.position,
                BLEND_TICK_RATE,
                TickPriority::Normal,
            );
        }
    }
}

/// Aeronautics' bucket of levitite blend.
pub struct LevititeBlendBucketItem;

impl ItemMetadata for LevititeBlendBucketItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("aeronautics", &[BLEND_BUCKET])
    }
}

impl ItemBehaviour for LevititeBlendBucketItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &Server,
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
        let Some(blend) = Block::from_registry_key(BLEND) else {
            return BlockActionResult::Pass;
        };
        world.set_block_state(&target, blend.default_state.id, BlockFlags::NOTIFY_ALL);
        play_named_sound(
            &world,
            "aeronautics:levitite_blend_empty",
            SoundCategory::Blocks,
            &target.to_centered_f64(),
            1.0,
            1.0,
            None,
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

/// Registers Aeronautics' items.
pub fn register_items(items: &mut ItemRegistry) {
    items.register(LevititeBlendBucketItem);
}
