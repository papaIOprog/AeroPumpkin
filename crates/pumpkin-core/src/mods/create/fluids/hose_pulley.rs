//! Create's hose pulley: extends a hose downward kinetically and drains or
//! fills large world bodies of fluid through its pipe side.
//!
//! Ported from `com.simibubi.create.content.fluids.hosePulley` and `transfer`
//! (`HosePulleyBlock`, `HosePulleyBlockEntity`, `HosePulleyFluidHandler`,
//! `FluidDrainingBehaviour`, `FluidFillingBehaviour`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::{
    FluidHandler, FluidStack, FluidTank, canonical_fluid, source_block_state_for, source_fluid_at,
};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{direction_name, set_props};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::wrench;
use crate::world::World;

/// `AllBlocks.HOSE_PULLEY` / `AllBlockEntityTypes.HOSE_PULLEY`.
pub const HOSE_PULLEY: &str = "create:hose_pulley";
/// `CStress` impact for `create:hose_pulley`.
pub const STRESS_IMPACT: f32 = 4.0;
/// `CFluids.hosePulleyRange` default.
const MAX_RANGE: i32 = 128;
/// `CFluids.hosePulleyBlockThreshold` default (10000 -> infinite water/lava).
const INFINITE_THRESHOLD: usize = 10_000;

struct HoseState {
    offset: f32,
    is_moving: bool,
    infinite: bool,
}

impl Default for HoseState {
    fn default() -> Self {
        Self {
            offset: 0.0,
            is_moving: false,
            infinite: false,
        }
    }
}

/// Create's `HosePulleyBlockEntity`.
pub struct HosePulleyBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    tank: FluidTank,
    state: Mutex<HoseState>,
}

impl HosePulleyBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            tank: FluidTank::new(1500),
            state: Mutex::new(HoseState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        if let Some(off) = nbt.get_compound("Offset") {
            be.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .offset = off.get_float("Value").unwrap_or(0.0).max(0.0);
        }
        if let Some(t) = nbt.get_compound("Tank") {
            be.tank.read_nbt(t);
        }
        be
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[must_use]
    pub fn has_pipe_towards(&self, world: &World, side: BlockDirection) -> bool {
        pipe_side_of(world.get_block_state_id(&self.position)) == Some(side)
    }

    #[must_use]
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        Arc::new(HoseFluidHandler {
            pulley: Arc::clone(self),
            world: Arc::clone(world),
        })
    }

    fn root_pos(&self) -> BlockPos {
        let off = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .offset
            .ceil() as i32;
        self.position.down_height(off.max(1))
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

/// Pipe connection face of `create:hose_pulley`: `facing.counter_clockwise`.
#[must_use]
pub fn pipe_side_of(state: BlockStateId) -> Option<BlockDirection> {
    let facing = crate::mods::create::decoration::facing_of(state)?;
    Some(facing.clockwise_around(Axis::Y).opposite())
}

/// Shaft connection face of `create:hose_pulley`: `facing.clockwise`.
/// The pipe connects on the opposite side (`facing.counter_clockwise`).
#[must_use]
pub fn shaft_side_of(state: BlockStateId) -> Option<BlockDirection> {
    let facing = crate::mods::create::decoration::facing_of(state)?;
    Some(facing.clockwise_around(Axis::Y))
}

struct HoseFluidHandler {
    pulley: Arc<HosePulleyBlockEntity>,
    world: Arc<World>,
}

impl FluidHandler for HoseFluidHandler {
    fn tanks(&self) -> usize {
        1
    }

    fn fluid_in_tank(&self, tank: usize) -> FluidStack {
        if tank != 0 {
            FluidStack::EMPTY
        } else {
            self.pulley.tank.fluid()
        }
    }

    fn tank_capacity(&self, tank: usize) -> i32 {
        if tank != 0 {
            0
        } else {
            self.pulley.tank.capacity()
        }
    }

    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        if resource.is_empty() || source_block_state_for(&resource.id).is_none() {
            return 0;
        }
        let moving = self
            .pulley
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_moving;
        if moving {
            return 0;
        }
        let filled = self.pulley.tank.fill(resource, simulate);
        if !simulate && self.pulley.tank.fluid().amount >= 1000 {
            let root = self.pulley.root_pos();
            if let Some(state_id) = source_block_state_for(&resource.id)
                && deposit_fluid_block(&self.world, root, &resource.id, state_id)
            {
                let _ = self.pulley.tank.drain(1000, false);
                self.pulley.sync(&self.world);
            }
        }
        filled
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        if max_drain <= 0 {
            return FluidStack::EMPTY;
        }
        let moving = self
            .pulley
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_moving;
        if moving {
            return FluidStack::EMPTY;
        }
        if self.pulley.tank.fluid().amount >= max_drain {
            return self.pulley.tank.drain(max_drain, simulate);
        }
        let root = self.pulley.root_pos();
        let Some((fluid_id, infinite)) = pull_fluid_block(&self.world, root, simulate) else {
            return self.pulley.tank.drain(max_drain, simulate);
        };
        if !simulate {
            self.pulley
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .infinite = infinite;
            self.pulley
                .tank
                .fill(&FluidStack::new(fluid_id, 1000), false);
            self.pulley.sync(&self.world);
            return self.pulley.tank.drain(max_drain, false);
        }
        FluidStack::new(fluid_id, max_drain.min(1000))
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        if resource.is_empty() {
            return FluidStack::EMPTY;
        }
        let preview = self.drain(resource.amount, true);
        if !preview.same_fluid(resource) {
            return FluidStack::EMPTY;
        }
        if simulate {
            preview
        } else {
            self.drain(resource.amount, false)
        }
    }
}

/// Drains the highest/farthest source block in the fluid pool connected to `root`
/// (up to 4096 BFS nodes per pull; marks infinite for huge water/lava bodies).
fn pull_fluid_block(
    world: &Arc<World>,
    root: BlockPos,
    simulate: bool,
) -> Option<(&'static str, bool)> {
    let fluid_id = source_fluid_at(world, &root)?;
    let allow_infinite = matches!(fluid_id, "minecraft:water" | "minecraft:lava");
    let mut visited = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut best = root;
    let mut best_key = (root.0.y, 0i32);

    while let Some(pos) = queue.pop_front() {
        let dist_sq =
            (pos.0.x - root.0.x).pow(2) + (pos.0.y - root.0.y).pow(2) + (pos.0.z - root.0.z).pow(2);
        let key = (pos.0.y, dist_sq);
        if key > best_key {
            best_key = key;
            best = pos;
        }
        if visited.len() >= INFINITE_THRESHOLD {
            return Some((fluid_id, allow_infinite));
        }
        if visited.len() >= 4096 {
            break;
        }
        for dir in [
            BlockDirection::Up,
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::East,
            BlockDirection::West,
        ] {
            let next = pos.offset(dir.to_offset());
            if visited.contains(&next) {
                continue;
            }
            if (next.0.x - root.0.x).abs() > MAX_RANGE || (next.0.z - root.0.z).abs() > MAX_RANGE {
                continue;
            }
            if source_fluid_at(world, &next) == Some(fluid_id) {
                visited.insert(next);
                queue.push_back(next);
            }
        }
    }
    if !simulate {
        world.set_block_state(&best, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
    }
    Some((fluid_id, false))
}

/// Fills the lowest/closest empty space in the basin below `root` with `state_id`.
fn deposit_fluid_block(
    world: &Arc<World>,
    root: BlockPos,
    fluid_id: &str,
    state_id: BlockStateId,
) -> bool {
    let canon = canonical_fluid(fluid_id);
    let mut visited = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut best: Option<(BlockPos, (i32, i32))> = None;

    while let Some(pos) = queue.pop_front() {
        let (_, st) = world.get_block_and_state(&pos);
        let existing_fluid = source_fluid_at(world, &pos);
        if existing_fluid.is_none() && st.replaceable() {
            let dist_sq = (pos.0.x - root.0.x).pow(2) + (pos.0.z - root.0.z).pow(2);
            let key = (pos.0.y, dist_sq);
            if best.is_none_or(|(_, bk)| key < bk) {
                best = Some((pos, key));
            }
        }
        if visited.len() >= 2048 {
            break;
        }
        if existing_fluid == Some(canon) || st.replaceable() {
            for dir in [
                BlockDirection::Down,
                BlockDirection::North,
                BlockDirection::South,
                BlockDirection::East,
                BlockDirection::West,
            ] {
                let next = pos.offset(dir.to_offset());
                if !world.is_in_build_limit(next) || visited.contains(&next) {
                    continue;
                }
                if (next.0.x - root.0.x).abs() > 32
                    || (next.0.z - root.0.z).abs() > 32
                    || root.0.y - next.0.y > 32
                {
                    continue;
                }
                let (_, nst) = world.get_block_and_state(&next);
                if source_fluid_at(world, &next) == Some(canon) || nst.replaceable() {
                    visited.insert(next);
                    queue.push_back(next);
                }
            }
        }
    }
    if let Some((target, _)) = best {
        world.set_block_state(&target, state_id, BlockFlags::NOTIFY_ALL);
        true
    } else {
        false
    }
}

impl KineticEntity for HosePulleyBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for HosePulleyBlockEntity {
    fn resource_location(&self) -> &'static str {
        HOSE_PULLEY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let speed = self.lock_kinetic().effective_speed();
        let delta = kinetics::convert_to_linear(speed);
        let changed = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = s.offset;
            if delta.abs() > 0.0 {
                let next = (s.offset + delta).clamp(0.0, MAX_RANGE as f32);
                let check_y = next.ceil() as i32;
                let probe = self.position.down_height(check_y.max(1));
                let blocked = delta > 0.0
                    && check_y > 0
                    && !world.get_block_state(&probe).replaceable()
                    && source_fluid_at(world, &probe).is_none();
                if !blocked {
                    s.offset = next;
                }
            }
            s.is_moving = (s.offset - prev).abs() > 1e-5;
            s.is_moving
        };
        if changed {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut off = NbtCompound::new();
        off.put_float("Value", s.offset);
        off.put_float("Target", s.offset);
        off.put_float("Speed", 0.0);
        nbt.put_compound("Offset", off);
        nbt.put_bool("Infinite", s.infinite);
        drop(s);
        nbt.put_compound("Tank", self.tank.write_nbt());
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

/// Create's `HosePulleyBlock` (`create:hose_pulley`).
pub struct HosePulleyBlock;

impl BlockMetadata for HosePulleyBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[HOSE_PULLEY])
    }
}

impl BlockBehaviour for HosePulleyBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(HosePulleyBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(be) = args.world.get_block_entity(args.position)
        {
            kinetics::removed(args.world, &be);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}
