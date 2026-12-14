//! Create's fluid pipes, encased/glass pipes, mechanical pump, smart fluid pipe,
//! and fluid valve.
//!
//! Ported from `com.simibubi.create.content.fluids.pipes` and `pump`
//! (`FluidPipeBlock`, `EncasedPipeBlock`, `GlassFluidPipeBlock`, `PumpBlock`,
//! `PumpBlockEntity`, `SmartFluidPipeBlock`, `FluidValveBlock`, `FluidNetwork`,
//! `OpenEndedPipe`, `VanillaFluidTargets`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockStateId, FacingExt, HorizontalFacingExt, mods,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::{
    FluidHandler, FluidStack, canonical_fluid, fluid_from_item, fluid_handler_at,
    has_fluid_handler_at, source_block_state_for, source_fluid_at,
};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetStateForNeighborUpdateArgs, OnPlaceArgs, OnShortInteractArgs,
    OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, flag, set_props};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::logistics::filter::FilteringBehaviour;
use crate::mods::create::logistics::inventory;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::world::World;

/// Block / BE registry names.
pub const FLUID_PIPE: &str = "create:fluid_pipe";
pub const ENCASED_FLUID_PIPE: &str = "create:encased_fluid_pipe";
pub const GLASS_FLUID_PIPE: &str = "create:glass_fluid_pipe";
pub const MECHANICAL_PUMP: &str = "create:mechanical_pump";
pub const SMART_FLUID_PIPE: &str = "create:smart_fluid_pipe";
pub const FLUID_VALVE: &str = "create:fluid_valve";

/// `CStress` impact for `create:mechanical_pump`.
pub const PUMP_STRESS_IMPACT: f32 = 4.0;
/// `CFluids.mechanicalPumpRange` default (16 blocks).
const MAX_PUMP_RANGE: usize = 16;

/// Visual fluid flow stored on a pipe BE for client rendering (`FluidTransportBehaviour`).
#[derive(Default)]
struct PipeFlowVisual {
    fluid: FluidStack,
    inbound_dir: Option<BlockDirection>,
    outbound_dir: Option<BlockDirection>,
    pressure: f32,
    ttl: i32,
}

/// Create's `FluidPipeBlockEntity` / `StraightPipeBlockEntity`.
pub struct FluidPipeBlockEntity {
    position: BlockPos,
    kind: &'static str,
    visual: Mutex<PipeFlowVisual>,
}

impl FluidPipeBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos, kind: &str) -> Self {
        Self {
            position,
            kind: static_pipe_kind(kind),
            visual: Mutex::new(PipeFlowVisual::default()),
        }
    }

    #[must_use]
    pub fn read(_nbt: &NbtCompound, position: BlockPos, kind: &str) -> Self {
        Self::new(position, kind)
    }

    fn note_flow(
        &self,
        world: &Arc<World>,
        fluid: &FluidStack,
        inbound: Option<BlockDirection>,
        outbound: Option<BlockDirection>,
        pressure: f32,
    ) {
        let mut v = self
            .visual
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = !v.fluid.same_fluid(fluid)
            || v.inbound_dir != inbound
            || v.outbound_dir != outbound
            || (v.pressure - pressure).abs() > 1.0;
        v.fluid = fluid.clone();
        v.inbound_dir = inbound;
        v.outbound_dir = outbound;
        v.pressure = pressure;
        v.ttl = 10;
        drop(v);
        if changed && let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

fn static_pipe_kind(kind: &str) -> &'static str {
    match kind {
        ENCASED_FLUID_PIPE => ENCASED_FLUID_PIPE,
        GLASS_FLUID_PIPE => GLASS_FLUID_PIPE,
        _ => FLUID_PIPE,
    }
}

impl BlockEntity for FluidPipeBlockEntity {
    fn resource_location(&self) -> &'static str {
        self.kind
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let cleared = {
            let mut v = self
                .visual
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if v.ttl > 0 {
                v.ttl -= 1;
                if v.ttl == 0 {
                    v.fluid = FluidStack::EMPTY;
                    v.pressure = 0.0;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if cleared && let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let v = self
            .visual
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if v.fluid.is_empty() || v.pressure <= 0.0 {
            return;
        }
        for (dir, inbound) in [(v.inbound_dir, true), (v.outbound_dir, false)] {
            let Some(side) = dir else {
                continue;
            };
            let mut conn = NbtCompound::new();
            conn.put(
                "Pressure",
                NbtTag::List(vec![
                    NbtTag::Float(if inbound { v.pressure } else { 0.0 }),
                    NbtTag::Float(if inbound { 0.0 } else { v.pressure }),
                ]),
            );
            let mut flow = NbtCompound::new();
            flow.put_compound("Fluid", v.fluid.write_nbt());
            flow.put_bool("In", inbound);
            conn.put_compound("Flow", flow);
            nbt.put_compound(direction_name(side), conn);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position, FLUID_PIPE)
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

/// Create's `SmartFluidPipeBlockEntity`: straight pipe with fluid filter.
pub struct SmartFluidPipeBlockEntity {
    position: BlockPos,
    filtering: FilteringBehaviour,
}

impl SmartFluidPipeBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        be.filtering.read_nbt(nbt);
        be
    }

    /// Tests whether `fluid` is permitted through this smart fluid pipe.
    #[must_use]
    pub fn allows_fluid(&self, fluid: &FluidStack) -> bool {
        let filter = self.filtering.filter();
        if filter.is_empty() || fluid.is_empty() {
            return true;
        }
        if let Some((expected, _)) = fluid_from_item(&filter) {
            return expected.same_fluid(fluid);
        }
        true
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for SmartFluidPipeBlockEntity {
    fn resource_location(&self) -> &'static str {
        SMART_FLUID_PIPE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.filtering.write_nbt(nbt);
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

/// Create's `FluidValveBlockEntity`: opens when speed > 0, closes when speed <= 0.
pub struct FluidValveBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    pointer: Mutex<f32>,
}

impl FluidValveBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            pointer: Mutex::new(0.0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        if let Some(p) = nbt.get_compound("Pointer") {
            *be.pointer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                p.get_float("Value").unwrap_or(0.0);
        }
        be
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl KineticEntity for FluidValveBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
}

impl BlockEntity for FluidValveBlockEntity {
    fn resource_location(&self) -> &'static str {
        FLUID_VALVE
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
        if speed == 0.0 {
            return;
        }
        let target = if speed > 0.0 { 1.0f32 } else { 0.0f32 };
        let step = (speed.abs() / 16.0 / 20.0).clamp(0.0, 1.0);
        let new_val = {
            let mut ptr = self
                .pointer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if (*ptr - target).abs() < 1e-4 {
                return;
            }
            if *ptr < target {
                *ptr = (*ptr + step).min(target);
            } else {
                *ptr = (*ptr - step).max(target);
            }
            *ptr
        };
        let (block, state) = world.get_block_and_state(&self.position);
        if block.name == FLUID_VALVE {
            let want_enabled = if new_val >= 1.0 - 1e-4 {
                Some(true)
            } else if new_val <= 1e-4 {
                Some(false)
            } else {
                None
            };
            if let Some(enabled) = want_enabled
                && flag(state.id, "enabled") != enabled
            {
                let next = set_props(block, state.id, &[("enabled", bool_str(enabled))]);
                world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            }
        }
        self.sync(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
        let val = *self
            .pointer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ptr = NbtCompound::new();
        ptr.put_float("Value", val);
        ptr.put_float("Target", val);
        ptr.put_float("Speed", 0.0);
        nbt.put_compound("Pointer", ptr);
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

/// Create's `PumpBlockEntity`: drives fluid flow through connected pipes at
/// `max(1, floor(|speed| / 2))` mB/tick up to `MAX_PUMP_RANGE` (16) blocks.
pub struct PumpBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    /// Open-ended pipe pull/push accumulation buffer (1000 mB).
    open_end_buffer: Mutex<FluidStack>,
}

impl PumpBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            open_end_buffer: Mutex::new(FluidStack::EMPTY),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        be
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs Layer I–III fluid transfer along pipes attached to this pump's pull
    /// (`facing.opposite()`) and push (`facing`) sides.
    fn tick_pump(&self, world: &Arc<World>) {
        let speed = self.lock_kinetic().effective_speed().abs();
        if speed <= 0.0 {
            return;
        }
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = crate::mods::create::decoration::facing_of(state) else {
            return;
        };
        let flow_rate = ((speed / 2.0) as i32).max(1);

        // Discover upstream sources (pull side) and downstream targets (push side).
        let (sources, in_pipes) = discover_endpoints(world, self.position, facing.opposite());
        let (targets, out_pipes) = discover_endpoints(world, self.position, facing);
        if sources.is_empty() || targets.is_empty() {
            return;
        }

        // Try draining up to `flow_rate` from the first available upstream source.
        let mut drained = FluidStack::EMPTY;
        let mut used_source: Option<&Endpoint> = None;
        for src in &sources {
            let preview = drain_endpoint(world, src, &self.open_end_buffer, flow_rate, true);
            if preview.is_empty() {
                continue;
            }
            if !pipes_allow_fluid(world, &in_pipes, &preview)
                || !pipes_allow_fluid(world, &out_pipes, &preview)
            {
                continue;
            }
            drained = preview;
            used_source = Some(src);
            break;
        }
        let Some(src) = used_source else {
            return;
        };

        // Two-pass even distribution across downstream targets.
        let mut accepted_total = 0i32;
        let n = targets.len() as i32;
        let per = (drained.amount / n).max(1);
        let mut rem = drained.amount;
        for dst in &targets {
            if rem <= 0 {
                break;
            }
            let offer = FluidStack::new(&drained.id, per.min(rem));
            let took = fill_endpoint(world, dst, &self.open_end_buffer, &offer, true);
            accepted_total += took;
            rem -= took;
        }
        if accepted_total <= 0 {
            return;
        }

        // Execute drain and fill.
        let actual = drain_endpoint(world, src, &self.open_end_buffer, accepted_total, false);
        if actual.is_empty() {
            return;
        }
        let mut to_give = actual.amount;
        let per_exec = (to_give / n).max(1);
        for dst in &targets {
            if to_give <= 0 {
                break;
            }
            let offer = FluidStack::new(&actual.id, per_exec.min(to_give));
            let gave = fill_endpoint(world, dst, &self.open_end_buffer, &offer, false);
            to_give -= gave;
        }

        // Sync visual fluid flow on traversed pipes.
        for &(pipe_pos, in_dir, out_dir) in in_pipes.iter().chain(out_pipes.iter()) {
            if let Some(be) = world.get_block_entity(&pipe_pos)
                && let Some(pipe_be) = be.as_any().downcast_ref::<FluidPipeBlockEntity>()
            {
                pipe_be.note_flow(world, &actual, in_dir, out_dir, speed);
            }
        }
    }
}

impl KineticEntity for PumpBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        PUMP_STRESS_IMPACT
    }
}

impl BlockEntity for PumpBlockEntity {
    fn resource_location(&self) -> &'static str {
        MECHANICAL_PUMP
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
        self.tick_pump(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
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

enum Endpoint {
    Handler(Arc<dyn FluidHandler>),
    OpenEnd(BlockPos),
}

type PipeTrace = (BlockPos, Option<BlockDirection>, Option<BlockDirection>);

/// BFS through connected open pipes from `pump_pos` along `start_dir` up to
/// `MAX_PUMP_RANGE`, returning discovered fluid endpoints and traversed pipes.
fn discover_endpoints(
    world: &Arc<World>,
    pump_pos: BlockPos,
    start_dir: BlockDirection,
) -> (Vec<Endpoint>, Vec<PipeTrace>) {
    let mut endpoints = Vec::new();
    let mut pipes = Vec::new();
    let mut visited = HashSet::from([pump_pos]);
    let mut queue = VecDeque::new();
    let first = pump_pos.offset(start_dir.to_offset());
    queue.push_back((first, start_dir.opposite(), 1usize));

    while let Some((pos, entered_from, dist)) = queue.pop_front() {
        if dist > MAX_PUMP_RANGE {
            continue;
        }
        if let Some(handler) = fluid_handler_at(world, &pos, Some(entered_from)) {
            endpoints.push(Endpoint::Handler(handler));
            continue;
        }
        let (block, state) = world.get_block_and_state(&pos);
        if is_pipe_like(block) {
            if !pipe_open_towards(block, state.id, entered_from) {
                continue;
            }
            if !visited.insert(pos) {
                continue;
            }
            let mut out_dir = None;
            for side in BlockDirection::all() {
                if side == entered_from || !pipe_open_towards(block, state.id, side) {
                    continue;
                }
                out_dir = Some(side);
                let next = pos.offset(side.to_offset());
                if !visited.contains(&next) {
                    queue.push_back((next, side.opposite(), dist + 1));
                }
            }
            pipes.push((pos, Some(entered_from), out_dir));
            continue;
        }
        // Open end facing air, liquid, cauldron, or beehive!
        if state.replaceable()
            || source_fluid_at(world, &pos).is_some()
            || matches!(
                block.id,
                id if id == Block::WATER_CAULDRON.id
                    || id == Block::LAVA_CAULDRON.id
                    || id == Block::BEEHIVE.id
                    || id == Block::BEE_NEST.id
            )
        {
            endpoints.push(Endpoint::OpenEnd(pos));
        }
    }
    (endpoints, pipes)
}

fn pipes_allow_fluid(world: &World, pipes: &[PipeTrace], fluid: &FluidStack) -> bool {
    for &(pos, _, _) in pipes {
        if let Some(be) = world.get_block_entity(&pos)
            && let Some(smart) = be.as_any().downcast_ref::<SmartFluidPipeBlockEntity>()
            && !smart.allows_fluid(fluid)
        {
            return false;
        }
    }
    true
}

fn drain_endpoint(
    world: &Arc<World>,
    endpoint: &Endpoint,
    buffer: &Mutex<FluidStack>,
    max_drain: i32,
    simulate: bool,
) -> FluidStack {
    match endpoint {
        Endpoint::Handler(h) => h.drain(max_drain, simulate),
        Endpoint::OpenEnd(pos) => drain_open_end(world, *pos, buffer, max_drain, simulate),
    }
}

fn fill_endpoint(
    world: &Arc<World>,
    endpoint: &Endpoint,
    buffer: &Mutex<FluidStack>,
    resource: &FluidStack,
    simulate: bool,
) -> i32 {
    match endpoint {
        Endpoint::Handler(h) => h.fill(resource, simulate),
        Endpoint::OpenEnd(pos) => fill_open_end(world, *pos, buffer, resource, simulate),
    }
}

/// `OpenEndedPipe.drain` + `VanillaFluidTargets.drainBlock`.
fn drain_open_end(
    world: &Arc<World>,
    pos: BlockPos,
    buffer: &Mutex<FluidStack>,
    max_drain: i32,
    simulate: bool,
) -> FluidStack {
    let mut buf = buffer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !buf.is_empty() {
        let take = max_drain.min(buf.amount);
        let out = FluidStack::new(&buf.id, take);
        if !simulate {
            buf.amount -= take;
            if buf.amount <= 0 {
                *buf = FluidStack::EMPTY;
            }
        }
        return out;
    }
    drop(buf);

    let (block, state) = world.get_block_and_state(&pos);
    let pulled = if block.id == Block::LAVA_CAULDRON.id {
        if !simulate {
            world.set_block_state(
                &pos,
                Block::CAULDRON.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }
        FluidStack::new("minecraft:lava", 1000)
    } else if block.id == Block::WATER_CAULDRON.id
        && block
            .properties(state.id)
            .is_some_and(|p| p.to_props().iter().any(|(k, v)| *k == "level" && *v == "3"))
    {
        if !simulate {
            world.set_block_state(
                &pos,
                Block::CAULDRON.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }
        FluidStack::new("minecraft:water", 1000)
    } else if let Some(fluid_id) = source_fluid_at(world, &pos) {
        if !simulate {
            // Preserve infinite 2x2 water sources (2+ adjacent water source blocks).
            let infinite_water = fluid_id == "minecraft:water"
                && [
                    BlockDirection::North,
                    BlockDirection::South,
                    BlockDirection::East,
                    BlockDirection::West,
                ]
                .into_iter()
                .filter(|d| {
                    source_fluid_at(world, &pos.offset(d.to_offset())) == Some("minecraft:water")
                })
                .count()
                    >= 2;
            if !infinite_water {
                world.set_block_state(&pos, Block::AIR.default_state.id, BlockFlags::NOTIFY_ALL);
            }
        }
        FluidStack::new(fluid_id, 1000)
    } else {
        return FluidStack::EMPTY;
    };

    let take = max_drain.min(pulled.amount);
    if !simulate && pulled.amount > take {
        *buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            FluidStack::new(&pulled.id, pulled.amount - take);
    }
    FluidStack::new(&pulled.id, take)
}

/// `OpenEndedPipe.fill` + `FluidReactions.handlePipeSpillCollision`.
fn fill_open_end(
    world: &Arc<World>,
    pos: BlockPos,
    buffer: &Mutex<FluidStack>,
    resource: &FluidStack,
    simulate: bool,
) -> i32 {
    let Some(place_state) = source_block_state_for(&resource.id) else {
        return 0;
    };
    let (_, existing_state) = world.get_block_and_state(&pos);
    if !existing_state.replaceable() {
        return 0;
    }
    if simulate {
        return resource.amount;
    }
    let mut buf = buffer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if buf.is_empty() {
        *buf = resource.clone();
    } else if buf.same_fluid(resource) {
        buf.amount += resource.amount;
    } else {
        *buf = resource.clone();
    }
    let ready = buf.amount >= 1000;
    if ready {
        buf.amount -= 1000;
        if buf.amount <= 0 {
            *buf = FluidStack::EMPTY;
        }
    }
    drop(buf);
    if ready {
        // Check spill collision against an existing different fluid.
        if let Some(existing_fluid) = source_fluid_at(world, &pos)
            && canonical_fluid(existing_fluid) != canonical_fluid(&resource.id)
        {
            let reaction = match (
                canonical_fluid(&resource.id),
                canonical_fluid(existing_fluid),
            ) {
                ("minecraft:water", "minecraft:lava") => Some(Block::OBSIDIAN.default_state.id),
                ("minecraft:lava", "minecraft:water") => Some(Block::STONE.default_state.id),
                ("minecraft:lava", "create:honey") | ("create:honey", "minecraft:lava") => {
                    Block::from_registry_key("create:limestone").map(|b| b.default_state.id)
                }
                ("minecraft:lava", "create:chocolate") | ("create:chocolate", "minecraft:lava") => {
                    Block::from_registry_key("create:scoria").map(|b| b.default_state.id)
                }
                _ => None,
            };
            if let Some(solid) = reaction {
                world.set_block_state(&pos, solid, BlockFlags::NOTIFY_ALL);
                return resource.amount;
            }
        }
        world.set_block_state(&pos, place_state, BlockFlags::NOTIFY_ALL);
    }
    resource.amount
}

fn is_pipe_like(block: &Block) -> bool {
    matches!(
        block.name,
        FLUID_PIPE
            | ENCASED_FLUID_PIPE
            | GLASS_FLUID_PIPE
            | MECHANICAL_PUMP
            | SMART_FLUID_PIPE
            | FLUID_VALVE
    )
}

/// Whether `block`/`state` has an open fluid pipe port toward `side`.
#[must_use]
pub fn pipe_open_towards(block: &Block, state: BlockStateId, side: BlockDirection) -> bool {
    match block.name {
        FLUID_PIPE | ENCASED_FLUID_PIPE => flag(state, direction_name(side)),
        GLASS_FLUID_PIPE => {
            mods::state_prop(state, "axis")
                == Some(crate::mods::create::contraption::axis_name(side.to_axis()))
        }
        MECHANICAL_PUMP => crate::mods::create::decoration::facing_of(state)
            .is_some_and(|f| f.to_axis() == side.to_axis()),
        SMART_FLUID_PIPE => smart_pipe_axis(state) == side.to_axis(),
        FLUID_VALVE => flag(state, "enabled") && valve_pipe_axis(state) == Some(side.to_axis()),
        _ => false,
    }
}

fn smart_pipe_axis(state: BlockStateId) -> Axis {
    if mods::state_prop(state, "face") == Some("wall") {
        Axis::Y
    } else {
        crate::mods::create::decoration::facing_of(state).map_or(Axis::Z, |f| f.to_axis())
    }
}

fn valve_pipe_axis(state: BlockStateId) -> Option<Axis> {
    let facing = crate::mods::create::decoration::facing_of(state)?;
    let along_first = flag(state, "axis_along_first");
    // Shaft axis uses `along_first`; pipe runs along the remaining perpendicular axis (`!along_first`).
    Some(kinetics::rotation::axis_across(facing, !along_first))
}

fn can_connect_pipe(world: &World, pos: &BlockPos, side: BlockDirection) -> bool {
    let neighbor = pos.offset(side.to_offset());
    let (block, state) = world.get_block_and_state(&neighbor);
    if is_pipe_like(block) {
        if block.name == FLUID_PIPE {
            return true;
        }
        return pipe_open_towards(block, state.id, side.opposite())
            || (block.name == FLUID_VALVE && valve_pipe_axis(state.id) == Some(side.to_axis()));
    }
    has_fluid_handler_at(world, &neighbor, side.opposite())
}

fn compute_pipe_state(
    world: &World,
    block: &Block,
    state: BlockStateId,
    pos: &BlockPos,
) -> BlockStateId {
    let mut open = [false; 6];
    let dirs = BlockDirection::all();
    let mut count = 0usize;
    let mut only_dir = None;
    for (i, dir) in dirs.iter().enumerate() {
        if can_connect_pipe(world, pos, *dir) {
            open[i] = true;
            count += 1;
            only_dir = Some(*dir);
        }
    }
    if count == 1
        && let Some(dir) = only_dir
        && let Some(opp_idx) = dirs.iter().position(|&d| d == dir.opposite())
    {
        open[opp_idx] = true;
    } else if count == 0 {
        // Keep a straight axis open (default up/down or previous).
        for (i, dir) in dirs.iter().enumerate() {
            if flag(state, direction_name(*dir)) {
                open[i] = true;
                count += 1;
            }
        }
        if count == 0 {
            for (i, dir) in dirs.iter().enumerate() {
                if dir.to_axis() == Axis::Y {
                    open[i] = true;
                }
            }
        }
    }
    let props: Vec<(&str, &str)> = dirs
        .iter()
        .enumerate()
        .map(|(i, d)| (direction_name(*d), bool_str(open[i])))
        .collect();
    set_props(block, state, &props)
}

// ---------------------------------------------------------------------------
// Block Behaviours
// ---------------------------------------------------------------------------

/// Create's `FluidPipeBlock` (`create:fluid_pipe`).
pub struct FluidPipeBlock;

impl BlockMetadata for FluidPipeBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[FLUID_PIPE])
    }
}

impl BlockBehaviour for FluidPipeBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let base = set_props(
            args.block,
            args.block.default_state.id,
            &[("waterlogged", bool_str(args.replacing.water_source()))],
        );
        compute_pipe_state(args.world, args.block, base, args.position)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                    *args.position,
                    FLUID_PIPE,
                )));
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        compute_pipe_state(args.world, args.block, args.state_id, args.position)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if is_item(args.item_stack, "create:copper_casing")
            && let Some(encased) = Block::from_registry_key(ENCASED_FLUID_PIPE)
        {
            let props: Vec<(&str, &str)> = BlockDirection::all()
                .iter()
                .map(|d| {
                    (
                        direction_name(*d),
                        bool_str(flag(state, direction_name(*d))),
                    )
                })
                .collect();
            let next = set_props(encased, encased.default_state.id, &props);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            args.world
                .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                    *args.position,
                    ENCASED_FLUID_PIPE,
                )));
            return BlockActionResult::Success;
        }
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            if let Some(glass) = Block::from_registry_key(GLASS_FLUID_PIPE) {
                let axis = [Axis::X, Axis::Y, Axis::Z]
                    .into_iter()
                    .find(|&a| {
                        BlockDirection::all()
                            .iter()
                            .filter(|d| d.to_axis() == a)
                            .all(|d| flag(state, direction_name(*d)))
                    })
                    .unwrap_or(Axis::Y);
                let next = set_props(
                    glass,
                    glass.default_state.id,
                    &[
                        ("axis", crate::mods::create::contraption::axis_name(axis)),
                        ("waterlogged", bool_str(flag(state, "waterlogged"))),
                    ],
                );
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                args.world
                    .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                        *args.position,
                        GLASS_FLUID_PIPE,
                    )));
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `EncasedPipeBlock` (`create:encased_fluid_pipe`).
pub struct EncasedFluidPipeBlock;

impl BlockMetadata for EncasedFluidPipeBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[ENCASED_FLUID_PIPE])
    }
}

impl BlockBehaviour for EncasedFluidPipeBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                    *args.position,
                    ENCASED_FLUID_PIPE,
                )));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            if let Some(pipe) = Block::from_registry_key(FLUID_PIPE) {
                let state = args.world.get_block_state_id(args.position);
                let props: Vec<(&str, &str)> = BlockDirection::all()
                    .iter()
                    .map(|d| {
                        (
                            direction_name(*d),
                            bool_str(flag(state, direction_name(*d))),
                        )
                    })
                    .collect();
                let next = set_props(pipe, pipe.default_state.id, &props);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                args.world
                    .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                        *args.position,
                        FLUID_PIPE,
                    )));
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `GlassFluidPipeBlock` (`create:glass_fluid_pipe`).
pub struct GlassFluidPipeBlock;

impl BlockMetadata for GlassFluidPipeBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[GLASS_FLUID_PIPE])
    }
}

impl BlockBehaviour for GlassFluidPipeBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                    *args.position,
                    GLASS_FLUID_PIPE,
                )));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            if let Some(pipe) = Block::from_registry_key(FLUID_PIPE) {
                let state = args.world.get_block_state_id(args.position);
                let next =
                    compute_pipe_state(args.world, pipe, pipe.default_state.id, args.position);
                let next = set_props(
                    pipe,
                    next,
                    &[("waterlogged", bool_str(flag(state, "waterlogged")))],
                );
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                args.world
                    .add_block_entity(Arc::new(FluidPipeBlockEntity::new(
                        *args.position,
                        FLUID_PIPE,
                    )));
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `PumpBlock` (`create:mechanical_pump`).
pub struct MechanicalPumpBlock;

impl BlockMetadata for MechanicalPumpBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[MECHANICAL_PUMP])
    }
}

impl BlockBehaviour for MechanicalPumpBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let looking = args.player.get_entity().get_facing().to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            looking.opposite()
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(PumpBlockEntity::new(*args.position)));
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
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let state = args.world.get_block_state_id(args.position);
            if let Some(facing) = crate::mods::create::decoration::facing_of(state) {
                let flipped = set_props(
                    args.block,
                    state,
                    &[("facing", direction_name(facing.opposite()))],
                );
                args.world
                    .set_block_state(args.position, flipped, BlockFlags::NOTIFY_ALL);
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `SmartFluidPipeBlock` (`create:smart_fluid_pipe`).
pub struct SmartFluidPipeBlock;

impl BlockMetadata for SmartFluidPipeBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[SMART_FLUID_PIPE])
    }
}

impl BlockBehaviour for SmartFluidPipeBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked = args.direction.opposite();
        let horiz = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        let (face, facing) = match clicked {
            BlockDirection::Up => ("floor", horiz),
            BlockDirection::Down => ("ceiling", horiz),
            h => ("wall", h),
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("face", face),
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(SmartFluidPipeBlockEntity::new(*args.position)));
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(be) = args.world.get_block_entity(args.position) else {
            return BlockActionResult::Pass;
        };
        let Some(smart) = be.as_any().downcast_ref::<SmartFluidPipeBlockEntity>() else {
            return BlockActionResult::Pass;
        };
        if smart
            .filtering
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            smart.sync(args.world);
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}

/// Create's `FluidValveBlock` (`create:fluid_valve`).
pub struct FluidValveBlock;

impl BlockMetadata for FluidValveBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[FLUID_VALVE])
    }
}

impl BlockBehaviour for FluidValveBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let looking = args.player.get_entity().get_facing().to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            looking.opposite()
        };
        let preferred = kinetics::blocks::preferred_axis(args.world, args.position)
            .filter(|a| *a != facing.to_axis());
        let along_first = preferred.map_or_else(
            || facing.to_axis() != Axis::X,
            |a| kinetics::rotation::axis_across(facing, true) == a,
        );
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("axis_along_first", bool_str(along_first)),
                ("enabled", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FluidValveBlockEntity::new(*args.position)));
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

/// Ensures `ItemStack` and `inventory` stay imported cleanly.
const _: fn() -> Option<ItemStack> = || None;
pub fn _smart_pipe_at(world: &World, pos: &BlockPos) -> Option<Arc<SmartFluidPipeBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}
