//! Create's fluid tank, creative fluid tank, multiblock connectivity, and
//! `BoilerData` steam boiler heat/water/efficiency calculation.
//!
//! Ported from `com.simibubi.create.content.fluids.tank`
//! (`FluidTankBlock`, `FluidTankBlockEntity`, `CreativeFluidTankBlockEntity`,
//! `BoilerData`, `BoilerHeaters`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::mods::{self, HeatLevel};
use pumpkin_data::{Block, BlockDirection, BlockId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::{
    FluidHandler, FluidStack, FluidTank, canonical_fluid, fill_item_with_fluid, fluid_from_item,
};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnNeighborUpdateArgs,
    OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::kinetics::machines::burner;
use crate::mods::create::logistics::inventory;
use crate::mods::create::wrench;
use crate::world::World;

/// `AllBlocks.FLUID_TANK` / `AllBlockEntityTypes.FLUID_TANK`.
pub const FLUID_TANK: &str = "create:fluid_tank";
/// `AllBlocks.CREATIVE_FLUID_TANK` / `AllBlockEntityTypes.CREATIVE_FLUID_TANK`.
pub const CREATIVE_FLUID_TANK: &str = "create:creative_fluid_tank";

/// `CFluids.fluidTankCapacity` default: 8 buckets = 8000 mB per block.
pub const CAPACITY_PER_BLOCK: i32 = 8000;
/// `FluidTankBlockEntity.MAX_SIZE`.
const MAX_WIDTH: i32 = 3;
/// `CFluids.fluidTankMaxHeight` default.
const MAX_HEIGHT: i32 = 32;
/// `BoilerData.SAMPLE_RATE` (ticks per water supply sample).
const SAMPLE_RATE: i32 = 5;

/// `BoilerData`: tracks steam engines, whistles, active/passive heat and
/// sliding-window water supply on a fluid tank controller.
#[derive(Debug, Clone)]
pub struct BoilerData {
    pub water_supply: f32,
    pub active_heat: i32,
    pub passive_heat: bool,
    pub attached_engines: i32,
    pub attached_whistles: i32,
    pub needs_heat_update: bool,
    gathered_supply: f32,
    supply_over_time: [f32; 10],
    supply_index: usize,
    sample_ticks: i32,
}

impl Default for BoilerData {
    fn default() -> Self {
        Self {
            water_supply: 0.0,
            active_heat: 0,
            passive_heat: false,
            attached_engines: 0,
            attached_whistles: 0,
            needs_heat_update: true,
            gathered_supply: 0.0,
            supply_over_time: [0.0; 10],
            supply_index: 0,
            sample_ticks: 0,
        }
    }
}

impl BoilerData {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.attached_engines > 0 || self.attached_whistles > 0
    }

    #[must_use]
    pub fn max_heat_for_size(boiler_size: i32) -> i32 {
        (boiler_size / 4).min(18)
    }

    #[must_use]
    pub fn max_heat_for_water(&self) -> i32 {
        ((self.water_supply.ceil() as i32) / 10).min(18)
    }

    #[must_use]
    pub fn actual_heat(&self, boiler_size: i32) -> i32 {
        self.active_heat
            .min(Self::max_heat_for_size(boiler_size))
            .min(self.max_heat_for_water())
    }

    #[must_use]
    pub fn is_passive(&self, boiler_size: i32) -> bool {
        self.passive_heat
            && Self::max_heat_for_size(boiler_size) > 0
            && self.max_heat_for_water() > 0
    }

    /// `BoilerData.getEngineEfficiency(boilerSize)`.
    #[must_use]
    pub fn engine_efficiency(&self, boiler_size: i32) -> f32 {
        if self.attached_engines <= 0 {
            return 0.0;
        }
        if self.is_passive(boiler_size) {
            return (1.0 / 8.0) / self.attached_engines as f32;
        }
        if self.active_heat == 0 {
            return 0.0;
        }
        let actual = self.actual_heat(boiler_size);
        if self.attached_engines <= actual {
            1.0
        } else {
            actual as f32 / self.attached_engines as f32
        }
    }

    fn write_nbt(&self) -> NbtCompound {
        let mut c = NbtCompound::new();
        c.put_float("Supply", self.water_supply);
        c.put_int("ActiveHeat", self.active_heat);
        c.put_bool("PassiveHeat", self.passive_heat);
        c.put_int("Engines", self.attached_engines);
        c.put_int("Whistles", self.attached_whistles);
        c.put_bool("Update", self.needs_heat_update);
        c
    }

    fn read_nbt(c: &NbtCompound) -> Self {
        Self {
            water_supply: c.get_float("Supply").unwrap_or(0.0),
            active_heat: c.get_int("ActiveHeat").unwrap_or(0),
            passive_heat: c.get_bool("PassiveHeat").unwrap_or(false),
            attached_engines: c.get_int("Engines").unwrap_or(0),
            attached_whistles: c.get_int("Whistles").unwrap_or(0),
            needs_heat_update: c.get_bool("Update").unwrap_or(true),
            ..Self::default()
        }
    }
}

struct TankState {
    controller: Option<BlockPos>,
    width: i32,
    height: i32,
    window: bool,
    update_connectivity: bool,
    boiler: BoilerData,
    sync_countdown: i32,
}

impl Default for TankState {
    fn default() -> Self {
        Self {
            controller: None,
            width: 1,
            height: 1,
            window: true,
            update_connectivity: true,
            boiler: BoilerData::default(),
            sync_countdown: 0,
        }
    }
}

/// Create's `FluidTankBlockEntity` & `CreativeFluidTankBlockEntity`.
pub struct FluidTankBlockEntity {
    position: BlockPos,
    creative: bool,
    tank: FluidTank,
    state: Mutex<TankState>,
}

impl FluidTankBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos, creative: bool) -> Self {
        Self {
            position,
            creative,
            tank: FluidTank::new(CAPACITY_PER_BLOCK),
            state: Mutex::new(TankState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos, creative: bool) -> Self {
        let be = Self::new(position, creative);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.controller = inventory::read_block_pos(nbt, "Controller");
        s.update_connectivity = nbt.get_bool("Uninitialized").unwrap_or(false);
        if s.controller.is_none() {
            s.width = nbt.get_int("Size").unwrap_or(1).clamp(1, MAX_WIDTH);
            s.height = nbt.get_int("Height").unwrap_or(1).clamp(1, MAX_HEIGHT);
            s.window = nbt.get_bool("Window").unwrap_or(true);
            let cap = s.width * s.width * s.height * CAPACITY_PER_BLOCK;
            be.tank.set_capacity(cap);
            if let Some(content) = nbt.get_compound("TankContent") {
                be.tank.read_nbt(content);
            }
        }
        if let Some(boiler) = nbt.get_compound("Boiler") {
            s.boiler = BoilerData::read_nbt(boiler);
        }
        drop(s);
        be
    }

    #[must_use]
    pub const fn is_creative(&self) -> bool {
        self.creative
    }

    #[must_use]
    pub fn controller_pos(&self) -> BlockPos {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .controller
            .unwrap_or(self.position)
    }

    #[must_use]
    pub fn is_controller(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .controller
            .is_none()
    }

    #[must_use]
    pub fn boiler_size(&self) -> i32 {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.width * s.width * s.height
    }

    /// `FluidTankBlockEntity.getWidth`: the tanks along a side of the
    /// multiblock this tank is part of.
    #[must_use]
    pub fn width(&self) -> i32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .width
    }

    /// `FluidTankBlockEntity.getHeight`.
    #[must_use]
    pub fn height(&self) -> i32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .height
    }

    /// Reads `(is_active, is_heated, engine_efficiency)` from this tank's controller.
    #[must_use]
    pub fn boiler_status(&self, world: &World) -> (bool, bool, f32) {
        let ctrl_pos = self.controller_pos();
        let Some(ctrl) = tank_at(world, &ctrl_pos) else {
            return (false, false, 0.0);
        };
        let s = ctrl
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let size = s.width * s.width * s.height;
        let active = s.boiler.is_active();
        let heated = active && (s.boiler.is_passive(size) || s.boiler.actual_heat(size) > 0);
        let eff = s.boiler.engine_efficiency(size);
        (active, heated, eff)
    }

    /// Forces boiler re-evaluation on the controller (called when engines,
    /// whistles, or heat sources below change).
    pub fn notify_boiler_changed(&self, world: &World) {
        let ctrl_pos = self.controller_pos();
        if let Some(ctrl) = tank_at(world, &ctrl_pos) {
            ctrl.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .boiler
                .needs_heat_update = true;
        }
    }

    /// Direct fluid access (used by mounted fluid storage and tests).
    #[must_use]
    pub fn stored_fluid(&self) -> FluidStack {
        self.tank.fluid()
    }

    /// `FluidTankBlockEntity.getTankInventory().getCapacity()`.
    #[must_use]
    pub fn tank_capacity(&self) -> i32 {
        self.tank.capacity()
    }

    /// `FluidTankMountedStorage.unmount`: the fluid a contraption carried
    /// the tank's, written straight into its tank as it comes back.
    pub fn restore_fluid(&self, fluid: &FluidStack) {
        self.tank.set_fluid(fluid);
    }

    pub fn set_stored_fluid(&self, world: &Arc<World>, fluid: &FluidStack) {
        let ctrl_pos = self.controller_pos();
        if let Some(ctrl) = tank_at(world, &ctrl_pos) {
            ctrl.tank.set_fluid(fluid);
            ctrl.sync(world);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    /// Returns a `FluidHandler` delegating to the multiblock controller (or its
    /// `BoilerFluidHandler` when operating as a steam boiler).
    #[must_use]
    pub fn fluid_handler(self: &Arc<Self>, world: &Arc<World>) -> Arc<dyn FluidHandler> {
        let ctrl_pos = self.controller_pos();
        let ctrl = tank_at(world, &ctrl_pos).unwrap_or_else(|| Arc::clone(self));
        Arc::new(TankFluidHandler {
            controller: ctrl,
            world: Arc::clone(world),
        })
    }

    fn comparator_level(&self, world: &World) -> u8 {
        let ctrl_pos = self.controller_pos();
        let Some(ctrl) = tank_at(world, &ctrl_pos) else {
            return 0;
        };
        let fluid = ctrl.tank.fluid();
        if fluid.is_empty() {
            return 0;
        }
        let cap = ctrl.tank.capacity().max(1);
        let frac = (fluid.amount as f32 / cap as f32).clamp(0.0, 1.0);
        (1.0 + frac * 14.0).floor().clamp(0.0, 15.0) as u8
    }

    /// Scans multiblock bounds for attached engines, whistles, and heat below.
    fn evaluate_boiler(&self, world: &Arc<World>) {
        if !self.is_controller() {
            return;
        }
        let (w, h, was_active) = {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (s.width, s.height, s.boiler.is_active())
        };
        let mut engines = 0i32;
        let mut whistles = 0i32;
        for dx in 0..w {
            for dz in 0..w {
                for dy in 0..h {
                    let p = BlockPos::new(
                        self.position.0.x + dx,
                        self.position.0.y + dy,
                        self.position.0.z + dz,
                    );
                    for dir in BlockDirection::all() {
                        let adj = p.offset(dir.to_offset());
                        let (b, st) = world.get_block_and_state(&adj);
                        if b.name == super::steam::STEAM_ENGINE
                            && super::steam::engine_attached_dir(st.id) == dir.opposite()
                        {
                            engines += 1;
                        } else if b.name == super::steam::STEAM_WHISTLE
                            && super::steam::whistle_attached_dir(st.id) == dir.opposite()
                        {
                            whistles += 1;
                        }
                    }
                }
            }
        }
        let mut active_heat = 0i32;
        let mut passive_heat = false;
        for dx in 0..w {
            for dz in 0..w {
                let below = BlockPos::new(
                    self.position.0.x + dx,
                    self.position.0.y - 1,
                    self.position.0.z + dz,
                );
                match boiler_heat_at(world, &below) {
                    Some(0) => passive_heat = true,
                    Some(v) if v > 0 => active_heat += v,
                    _ => {}
                }
            }
        }
        if active_heat > 0 {
            passive_heat = false;
        }
        let now_active = engines > 0 || whistles > 0;
        {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.boiler.attached_engines = engines;
            s.boiler.attached_whistles = whistles;
            s.boiler.active_heat = active_heat;
            s.boiler.passive_heat = passive_heat;
            s.boiler.needs_heat_update = false;
            if now_active {
                s.window = false;
            }
        }
        if now_active != was_active {
            apply_multiblock_shapes(world, self.position, w, h, !now_active);
            self.sync(world);
        }
    }

    fn tick_boiler(&self, world: &Arc<World>) {
        if !self.is_controller() {
            return;
        }
        let needs_eval = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .boiler
            .needs_heat_update;
        if needs_eval {
            self.evaluate_boiler(world);
        }
        let mut changed = false;
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.boiler.is_active() {
            if self.creative {
                s.boiler.water_supply = 200.0;
            } else {
                s.boiler.sample_ticks += 1;
                if s.boiler.sample_ticks >= SAMPLE_RATE {
                    s.boiler.sample_ticks = 0;
                    let sample = s.boiler.gathered_supply / SAMPLE_RATE as f32;
                    s.boiler.gathered_supply = 0.0;
                    let idx = s.boiler.supply_index;
                    s.boiler.supply_over_time[idx] = sample;
                    s.boiler.supply_index = (idx + 1) % 10;
                    let prev = s.boiler.water_supply;
                    if s.boiler.supply_index == 0 {
                        s.boiler.water_supply = s
                            .boiler
                            .supply_over_time
                            .iter()
                            .copied()
                            .fold(0.0f32, f32::max);
                    } else {
                        s.boiler.water_supply = s.boiler.water_supply.max(sample);
                    }
                    if (s.boiler.water_supply - prev).abs() > 0.01 {
                        changed = true;
                    }
                }
            }
        }
        drop(s);
        if changed {
            self.sync(world);
        }
    }

    /// `ConnectivityHandler.formMulti`: searches for the largest rectangular
    /// vertical multiblock (`1x1`, `2x2`, or `3x3` by height up to 32) containing
    /// this tank block.
    fn form_multiblock(&self, world: &Arc<World>) {
        let block_name = if self.creative {
            CREATIVE_FLUID_TANK
        } else {
            FLUID_TANK
        };
        // Find lowest Y in our column first.
        let mut base_y = self.position.0.y;
        while base_y > world.get_bottom_y() {
            let below = BlockPos::new(self.position.0.x, base_y - 1, self.position.0.z);
            if world.get_block(&below).name != block_name {
                break;
            }
            base_y -= 1;
        }
        // Try widths 1..=3 and origins covering self.position.x / z.
        let mut best: Option<(BlockPos, i32, i32)> = None;
        for w in 1..=MAX_WIDTH {
            for ox in (self.position.0.x - w + 1)..=self.position.0.x {
                for oz in (self.position.0.z - w + 1)..=self.position.0.z {
                    let origin = BlockPos::new(ox, base_y, oz);
                    let Some(height) = measure_valid_multiblock(world, origin, w, block_name)
                    else {
                        continue;
                    };
                    let total = w * w * height;
                    let better = best.is_none_or(|(_, bw, bh)| {
                        let btotal = bw * bw * bh;
                        total > btotal || (total == btotal && w > bw)
                    });
                    if better {
                        best = Some((origin, w, height));
                    }
                }
            }
        }
        let Some((origin, w, h)) = best else {
            return;
        };

        // Gather existing fluid across all parts before reconfiguring.
        let mut total_fluid = FluidStack::EMPTY;
        let mut window = true;
        for dx in 0..w {
            for dz in 0..w {
                for dy in 0..h {
                    let p = BlockPos::new(origin.0.x + dx, origin.0.y + dy, origin.0.z + dz);
                    let Some(part) = tank_at(world, &p) else {
                        continue;
                    };
                    if !part.is_controller() {
                        continue;
                    }
                    let f = part.tank.fluid();
                    if !f.is_empty() {
                        if total_fluid.is_empty() {
                            total_fluid = f;
                        } else if total_fluid.same_fluid(&f) {
                            total_fluid.amount = total_fluid.amount.saturating_add(f.amount);
                        }
                    }
                    window &= part
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .window;
                }
            }
        }

        // Apply controller & part states.
        let cap = w * w * h * CAPACITY_PER_BLOCK;
        for dx in 0..w {
            for dz in 0..w {
                for dy in 0..h {
                    let p = BlockPos::new(origin.0.x + dx, origin.0.y + dy, origin.0.z + dz);
                    if let Some(part) = tank_at(world, &p) {
                        let mut s = part
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        s.update_connectivity = false;
                        if p == origin {
                            s.controller = None;
                            s.width = w;
                            s.height = h;
                            s.window = window;
                            s.boiler.needs_heat_update = true;
                            drop(s);
                            part.tank.set_capacity(cap);
                            part.tank.set_fluid(&total_fluid);
                        } else {
                            s.controller = Some(origin);
                            s.width = 1;
                            s.height = 1;
                            drop(s);
                            part.tank.set_capacity(CAPACITY_PER_BLOCK);
                            part.tank.set_fluid(&FluidStack::EMPTY);
                        }
                        part.sync(world);
                    }
                }
            }
        }
        apply_multiblock_shapes(world, origin, w, h, window);
    }

    /// `ConnectivityHandler.splitMulti`: resets every remaining part of this
    /// multiblock to 1x1x1 and distributes stored fluid so they reform next tick.
    fn split_multiblock(&self, world: &Arc<World>) {
        let ctrl_pos = self.controller_pos();
        let Some(ctrl) = tank_at(world, &ctrl_pos) else {
            return;
        };
        let (w, h, mut remaining_fluid) = {
            let s = ctrl
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (s.width, s.height, ctrl.tank.fluid())
        };
        for dx in 0..w {
            for dz in 0..w {
                for dy in 0..h {
                    let p = BlockPos::new(ctrl_pos.0.x + dx, ctrl_pos.0.y + dy, ctrl_pos.0.z + dz);
                    if p == self.position {
                        continue;
                    }
                    if let Some(part) = tank_at(world, &p) {
                        let mut s = part
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        s.controller = None;
                        s.width = 1;
                        s.height = 1;
                        s.update_connectivity = true;
                        s.boiler.needs_heat_update = true;
                        drop(s);
                        part.tank.set_capacity(CAPACITY_PER_BLOCK);
                        if self.creative {
                            part.tank.set_fluid(&remaining_fluid);
                        } else if !remaining_fluid.is_empty() {
                            let give = remaining_fluid.amount.min(CAPACITY_PER_BLOCK);
                            part.tank
                                .set_fluid(&FluidStack::new(&remaining_fluid.id, give));
                            remaining_fluid.amount -= give;
                            if remaining_fluid.amount <= 0 {
                                remaining_fluid = FluidStack::EMPTY;
                            }
                        } else {
                            part.tank.set_fluid(&FluidStack::EMPTY);
                        }
                        part.sync(world);
                    }
                }
            }
        }
    }
}

fn measure_valid_multiblock(
    world: &World,
    origin: BlockPos,
    w: i32,
    block_name: &str,
) -> Option<i32> {
    let mut fluid_kind: Option<String> = None;
    let mut h = 0i32;
    while h < MAX_HEIGHT {
        let y = origin.0.y + h;
        if y > world.get_top_y() {
            break;
        }
        let mut layer_ok = true;
        for dx in 0..w {
            for dz in 0..w {
                let p = BlockPos::new(origin.0.x + dx, y, origin.0.z + dz);
                if world.get_block(&p).name != block_name {
                    layer_ok = false;
                    break;
                }
                if let Some(part) = tank_at(world, &p) {
                    let f = part.tank.fluid();
                    if !f.is_empty() {
                        if let Some(ref existing) = fluid_kind {
                            if canonical_fluid(existing) != canonical_fluid(&f.id) {
                                layer_ok = false;
                                break;
                            }
                        } else {
                            fluid_kind = Some(f.id);
                        }
                    }
                }
            }
            if !layer_ok {
                break;
            }
        }
        if !layer_ok {
            break;
        }
        h += 1;
    }
    (h > 0).then_some(h)
}

fn apply_multiblock_shapes(world: &Arc<World>, origin: BlockPos, w: i32, h: i32, window: bool) {
    for dx in 0..w {
        for dz in 0..w {
            let shape = if !window {
                "plain"
            } else if w == 1 {
                "window"
            } else if w == 2 {
                match (dx, dz) {
                    (0, 0) => "window_nw",
                    (0, 1) => "window_sw",
                    (1, 0) => "window_ne",
                    _ => "window_se",
                }
            } else if (dx - dz).abs() == 1 {
                "window"
            } else {
                "plain"
            };
            for dy in 0..h {
                let p = BlockPos::new(origin.0.x + dx, origin.0.y + dy, origin.0.z + dz);
                let (block, state) = world.get_block_and_state(&p);
                if !matches!(block.name, FLUID_TANK | CREATIVE_FLUID_TANK) {
                    continue;
                }
                let next = set_props(
                    block,
                    state.id,
                    &[
                        ("bottom", bool_str(dy == 0)),
                        ("top", bool_str(dy == h - 1)),
                        ("shape", shape),
                    ],
                );
                if next != state.id {
                    world.set_block_state(&p, next, BlockFlags::NOTIFY_ALL);
                }
            }
        }
    }
}

/// `BoilerHeaters`: returns `Some(2)` for seething burner, `Some(1)` for
/// kindled/fading burner, `Some(0)` for passive heaters, `None` for unheated.
fn boiler_heat_at(world: &World, pos: &BlockPos) -> Option<i32> {
    let (block, state) = world.get_block_and_state(pos);
    if block.name == burner::BLAZE_BURNER {
        return match burner::heat_level(state.id) {
            Some(HeatLevel::Seething) => Some(2),
            Some(HeatLevel::Kindled | HeatLevel::Fading) => Some(1),
            Some(HeatLevel::Smouldering) => Some(0),
            _ => None,
        };
    }
    if block.name == burner::LIT_BLAZE_BURNER
        || block.id == Block::MAGMA_BLOCK.id
        || block.id == Block::LAVA.id
        || block.id == Block::FIRE.id
        || block.id == Block::SOUL_FIRE.id
        || (matches!(block.id, id if id == Block::CAMPFIRE.id || id == Block::SOUL_CAMPFIRE.id)
            && block.properties(state.id).is_some_and(|p| {
                p.to_props()
                    .iter()
                    .any(|(k, v)| *k == "lit" && *v == "true")
            }))
        || mods::block_has_tag(block, "create:passive_boiler_heaters")
    {
        return Some(0);
    }
    None
}

struct TankFluidHandler {
    controller: Arc<FluidTankBlockEntity>,
    world: Arc<World>,
}

impl FluidHandler for TankFluidHandler {
    fn tanks(&self) -> usize {
        1
    }

    fn fluid_in_tank(&self, tank: usize) -> FluidStack {
        if tank != 0 {
            return FluidStack::EMPTY;
        }
        let f = self.controller.tank.fluid();
        if self.controller.creative && !f.is_empty() {
            return FluidStack::new(&f.id, self.controller.tank.capacity());
        }
        f
    }

    fn tank_capacity(&self, tank: usize) -> i32 {
        if tank != 0 {
            0
        } else {
            self.controller.tank.capacity()
        }
    }

    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        if resource.is_empty() {
            return 0;
        }
        // Boiler mode: accepts water directly into `gathered_supply`.
        let boiler_active = self
            .controller
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .boiler
            .is_active();
        if boiler_active {
            if canonical_fluid(&resource.id) != "minecraft:water" {
                return 0;
            }
            let accepted = resource.amount.min(10000);
            if !simulate && accepted > 0 {
                self.controller
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .boiler
                    .gathered_supply += accepted as f32;
            }
            return accepted;
        }
        if self.controller.creative {
            return resource.amount;
        }
        let filled = self.controller.tank.fill(resource, simulate);
        if !simulate && filled > 0 {
            self.controller.sync(&self.world);
            self.world.update_neighbors(&self.controller.position, None);
        }
        filled
    }

    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        let boiler_active = self
            .controller
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .boiler
            .is_active();
        if boiler_active {
            return FluidStack::EMPTY;
        }
        if self.controller.creative {
            return self.controller.tank.drain(max_drain, true);
        }
        let drained = self.controller.tank.drain(max_drain, simulate);
        if !simulate && !drained.is_empty() {
            self.controller.sync(&self.world);
            self.world.update_neighbors(&self.controller.position, None);
        }
        drained
    }

    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        if resource.is_empty() {
            return FluidStack::EMPTY;
        }
        let matches = self.controller.tank.fluid().same_fluid(resource);
        if !matches {
            return FluidStack::EMPTY;
        }
        self.drain(resource.amount, simulate)
    }
}

impl BlockEntity for FluidTankBlockEntity {
    fn resource_location(&self) -> &'static str {
        if self.creative {
            CREATIVE_FLUID_TANK
        } else {
            FLUID_TANK
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let needs_form = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let f = s.update_connectivity;
            s.update_connectivity = false;
            f
        };
        if needs_form {
            self.form_multiblock(world);
        }
        self.tick_boiler(world);
        if self.tank.take_dirty() {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.sync_countdown += 1;
            if s.sync_countdown >= 8 {
                s.sync_countdown = 0;
                drop(s);
                self.sync(world);
            }
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.update_connectivity {
            nbt.put_bool("Uninitialized", true);
        }
        nbt.put_compound("Boiler", s.boiler.write_nbt());
        if let Some(ctrl) = s.controller {
            inventory::write_block_pos(nbt, "Controller", ctrl);
        } else {
            nbt.put_bool("Window", s.window);
            nbt.put_compound("TankContent", self.tank.write_nbt());
            nbt.put_int("Size", s.width);
            nbt.put_int("Height", s.height);
        }
        nbt.put_int("Luminosity", 0);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position, false)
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
pub fn tank_at(world: &World, pos: &BlockPos) -> Option<Arc<FluidTankBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Create's `FluidTankBlock` (`create:fluid_tank` and `create:creative_fluid_tank`).
pub struct FluidTankBlock<const CREATIVE: bool>;

impl<const CREATIVE: bool> BlockMetadata for FluidTankBlock<CREATIVE> {
    fn ids() -> Box<[BlockId]> {
        let name = if CREATIVE {
            CREATIVE_FLUID_TANK
        } else {
            FLUID_TANK
        };
        crate::mods::ported_blocks("create", &[name])
    }
}

impl<const CREATIVE: bool> BlockBehaviour for FluidTankBlock<CREATIVE> {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FluidTankBlockEntity::new(
                    *args.position,
                    CREATIVE,
                )));
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(tank) = tank_at(args.world, args.position) {
            tank.notify_boiler_changed(args.world);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(tank) = tank_at(args.world, args.position)
        {
            tank.split_multiblock(args.world);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            // Toggle window mode across the multiblock.
            if let Some(tank) = tank_at(args.world, args.position) {
                let ctrl_pos = tank.controller_pos();
                if let Some(ctrl) = tank_at(args.world, &ctrl_pos) {
                    let (w, h, next_window) = {
                        let mut s = ctrl
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if s.boiler.is_active() {
                            return BlockActionResult::Pass;
                        }
                        s.window = !s.window;
                        (s.width, s.height, s.window)
                    };
                    apply_multiblock_shapes(args.world, ctrl_pos, w, h, next_window);
                    ctrl.sync(args.world);
                    return BlockActionResult::Success;
                }
            }
            return BlockActionResult::Pass;
        }
        // Bucket / bottle interaction allowed in creative mode or on creative fluid tanks.
        let is_creative_player = args.player.gamemode.load() == GameMode::Creative;
        if !CREATIVE && !is_creative_player {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(tank) = tank_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let ctrl_pos = tank.controller_pos();
        let Some(ctrl) = tank_at(args.world, &ctrl_pos) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if let Some((fluid, empty_container)) = fluid_from_item(args.item_stack) {
            if CREATIVE {
                ctrl.tank
                    .set_fluid(&FluidStack::new(&fluid.id, ctrl.tank.capacity()));
                ctrl.sync(args.world);
                return BlockActionResult::Success;
            }
            let filled = ctrl.tank.fill(&fluid, false);
            if filled > 0 {
                if !is_creative_player {
                    *args.item_stack = empty_container;
                }
                ctrl.sync(args.world);
                return BlockActionResult::Success;
            }
        } else {
            let stored = ctrl.tank.fluid();
            if let Some((filled_item, cost)) = fill_item_with_fluid(args.item_stack, &stored) {
                if !CREATIVE {
                    let _ = ctrl.tank.drain(cost, false);
                    ctrl.sync(args.world);
                }
                if !is_creative_player {
                    *args.item_stack = filled_item;
                }
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(tank_at(args.world, args.position).map_or(0, |t| t.comparator_level(args.world)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boiler_efficiency_follows_create_formulas() {
        let mut b = BoilerData {
            attached_engines: 1,
            passive_heat: true,
            water_supply: 20.0,
            ..BoilerData::default()
        };
        // Passive 4-block boiler (size 4 -> maxHeatForSize=1, water=20 -> maxHeatForWater=2): eff = 1/8 = 0.125
        assert!((b.engine_efficiency(4) - 0.125).abs() < 1e-5);
        // Active lvl 4 boiler (16 blocks, 40 mB/t, 4 active heat) with 4 engines -> 1.0
        b.passive_heat = false;
        b.active_heat = 4;
        b.water_supply = 40.0;
        b.attached_engines = 4;
        assert!((b.engine_efficiency(16) - 1.0).abs() < 1e-5);
        // 8 engines on lvl 4 boiler -> 4/8 = 0.5
        b.attached_engines = 8;
        assert!((b.engine_efficiency(16) - 0.5).abs() < 1e-5);
    }
}
