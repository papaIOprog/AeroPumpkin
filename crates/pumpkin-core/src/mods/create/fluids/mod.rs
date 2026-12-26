//! Create's fluid network, tanks, boilers, pipes, pumps, valves, hose pulley,
//! item drain, spout, honey/chocolate fluids, steam engines and steam whistles.
//!
//! Ported from `com.simibubi.create.content.fluids`, `content.kinetics.steamEngine`,
//! `content.kinetics.flywheel`, and `content.decoration.steamWhistle`
//! (Create 6.0.10, MIT licensed).

pub mod hose_pulley;
pub mod pipe;
pub mod processing;
pub mod steam;
pub mod tank;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::world::World;

/// One fluid stack (`net.neoforged.neoforge.fluids.FluidStack`): registry id
/// plus volume in millibuckets (mB).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FluidStack {
    pub id: String,
    pub amount: i32,
}

impl FluidStack {
    pub const EMPTY: Self = Self {
        id: String::new(),
        amount: 0,
    };

    #[must_use]
    pub fn new(id: &str, amount: i32) -> Self {
        let canon = canonical_fluid(id);
        if canon == "minecraft:empty" || amount <= 0 {
            Self::EMPTY
        } else {
            Self {
                id: canon.to_owned(),
                amount,
            }
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.amount <= 0 || self.id.is_empty() || self.id == "minecraft:empty"
    }

    #[must_use]
    pub fn same_fluid(&self, other: &Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && canonical_fluid(&self.id) == canonical_fluid(&other.id)
    }

    #[must_use]
    pub fn matches_id(&self, id: &str) -> bool {
        !self.is_empty() && canonical_fluid(&self.id) == canonical_fluid(id)
    }

    #[must_use]
    pub fn matches_ingredient(&self, ing: &mods::FluidIngredient) -> bool {
        !self.is_empty()
            && self.amount >= ing.amount
            && ing.fluids.iter().any(|&f| self.matches_id(f))
    }

    /// `FluidStack.saveOptional`: `{ id, amount }` or `{}`.
    #[must_use]
    pub fn write_nbt(&self) -> NbtCompound {
        let mut c = NbtCompound::new();
        if !self.is_empty() {
            c.put_string("id", self.id.clone());
            c.put_int("amount", self.amount);
        }
        c
    }

    /// `FluidStack.parseOptional`.
    #[must_use]
    pub fn read_nbt(nbt: &NbtCompound) -> Self {
        let Some(id) = nbt.get_string("id") else {
            return Self::EMPTY;
        };
        let amount = nbt.get_int("amount").unwrap_or(0);
        Self::new(id, amount)
    }
}

/// Normalizes flowing fluid IDs to their still source fluid ID.
#[must_use]
pub fn canonical_fluid(id: &str) -> &str {
    match id {
        "minecraft:flowing_water" | "water" => "minecraft:water",
        "minecraft:flowing_lava" | "lava" => "minecraft:lava",
        "create:flowing_honey" => "create:honey",
        "create:flowing_chocolate" => "create:chocolate",
        "create:flowing_tea" => "create:tea",
        "create:flowing_potion" => "create:potion",
        "minecraft:flowing_milk" => "minecraft:milk",
        "aeronautics:flowing_levitite_blend" => "aeronautics:levitite_blend",
        other => other,
    }
}

/// Thread-safe single-tank buffer matching Create's `SmartFluidTank`.
pub struct FluidTank {
    fluid: Mutex<FluidStack>,
    capacity: Mutex<i32>,
    creative: bool,
    dirty: AtomicBool,
}

impl FluidTank {
    #[must_use]
    pub const fn new(capacity: i32) -> Self {
        Self {
            fluid: Mutex::new(FluidStack::EMPTY),
            capacity: Mutex::new(capacity),
            creative: false,
            dirty: AtomicBool::new(false),
        }
    }

    /// Creates a creative tank that infinitely supplies its stored fluid and
    /// absorbs incoming fluid without changing its stored stack.
    #[must_use]
    pub const fn new_creative(capacity: i32) -> Self {
        Self {
            fluid: Mutex::new(FluidStack::EMPTY),
            capacity: Mutex::new(capacity),
            creative: true,
            dirty: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn capacity(&self) -> i32 {
        *self
            .capacity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_capacity(&self, cap: i32) {
        *self
            .capacity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cap.max(0);
        let mut f = self
            .fluid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if f.amount > cap {
            f.amount = cap.max(0);
            if f.amount == 0 {
                *f = FluidStack::EMPTY;
            }
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    #[must_use]
    pub fn fluid(&self) -> FluidStack {
        self.fluid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_fluid(&self, stack: &FluidStack) {
        let cap = self.capacity();
        let mut next = if stack.is_empty() {
            FluidStack::EMPTY
        } else {
            FluidStack::new(&stack.id, stack.amount.min(cap))
        };
        if next.amount <= 0 {
            next = FluidStack::EMPTY;
        }
        *self
            .fluid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    pub fn fill(&self, resource: &FluidStack, simulate: bool) -> i32 {
        if resource.is_empty() {
            return 0;
        }
        if self.creative {
            return resource.amount;
        }
        let cap = self.capacity();
        let mut cur = self
            .fluid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cur.is_empty() {
            let filled = resource.amount.min(cap);
            if !simulate && filled > 0 {
                *cur = FluidStack::new(&resource.id, filled);
                self.dirty.store(true, Ordering::Relaxed);
            }
            return filled;
        }
        if !cur.same_fluid(resource) {
            return 0;
        }
        let space = (cap - cur.amount).max(0);
        let filled = resource.amount.min(space);
        if !simulate && filled > 0 {
            cur.amount += filled;
            self.dirty.store(true, Ordering::Relaxed);
        }
        filled
    }

    pub fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack {
        if max_drain <= 0 {
            return FluidStack::EMPTY;
        }
        let mut cur = self
            .fluid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cur.is_empty() {
            return FluidStack::EMPTY;
        }
        if self.creative {
            return FluidStack::new(&cur.id, max_drain);
        }
        let drained = max_drain.min(cur.amount);
        let out = FluidStack::new(&cur.id, drained);
        if !simulate && drained > 0 {
            cur.amount -= drained;
            if cur.amount <= 0 {
                *cur = FluidStack::EMPTY;
            }
            self.dirty.store(true, Ordering::Relaxed);
        }
        out
    }

    pub fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack {
        if resource.is_empty() {
            return FluidStack::EMPTY;
        }
        let matches = self
            .fluid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .same_fluid(resource);
        if !matches {
            return FluidStack::EMPTY;
        }
        self.drain(resource.amount, simulate)
    }

    /// `FluidTank.writeToNBT`: `{ Fluid: <FluidStack> }` or `{}`.
    #[must_use]
    pub fn write_nbt(&self) -> NbtCompound {
        let mut c = NbtCompound::new();
        let cur = self.fluid();
        if !cur.is_empty() {
            c.put_compound("Fluid", cur.write_nbt());
        }
        c
    }

    /// `FluidTank.readFromNBT`.
    pub fn read_nbt(&self, nbt: &NbtCompound) {
        let fluid = nbt
            .get_compound("Fluid")
            .map_or(FluidStack::EMPTY, FluidStack::read_nbt);
        self.set_fluid(&fluid);
    }

    /// Encodes one `SmartFluidTankBehaviour.TankSegment` compound.
    #[must_use]
    pub fn write_segment_nbt(&self) -> NbtCompound {
        let mut seg = NbtCompound::new();
        seg.put_compound("TankContent", self.write_nbt());
        let frac = if self.capacity() > 0 {
            (self.fluid().amount as f32 / self.capacity() as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut level = NbtCompound::new();
        level.put_float("Value", frac);
        level.put_float("Target", frac);
        level.put_float("Speed", 0.0);
        seg.put_compound("Level", level);
        seg
    }

    pub fn read_segment_nbt(&self, seg: &NbtCompound) {
        if let Some(content) = seg.get_compound("TankContent") {
            self.read_nbt(content);
        }
    }
}

/// Writes a `SmartFluidTankBehaviour` tank list (`"Tanks"`, `"InputTanks"`, `"OutputTanks"`).
pub fn write_tank_list(nbt: &mut NbtCompound, key: &str, tanks: &[FluidTank]) {
    let list: Vec<NbtTag> = tanks
        .iter()
        .map(|t| NbtTag::Compound(t.write_segment_nbt()))
        .collect();
    nbt.put(key, NbtTag::List(list));
}

/// Reads a `SmartFluidTankBehaviour` tank list.
pub fn read_tank_list(nbt: &NbtCompound, key: &str, tanks: &[FluidTank]) {
    let Some(list) = nbt.get_list(key) else {
        return;
    };
    for (tank, tag) in tanks.iter().zip(list) {
        if let Some(comp) = tag.extract_compound() {
            tank.read_segment_nbt(comp);
        }
    }
}

/// The `IFluidHandler` capability for Create fluid blocks.
pub trait FluidHandler: Send + Sync {
    fn tanks(&self) -> usize;
    fn fluid_in_tank(&self, tank: usize) -> FluidStack;
    fn tank_capacity(&self, tank: usize) -> i32;
    fn fill(&self, resource: &FluidStack, simulate: bool) -> i32;
    fn drain(&self, max_drain: i32, simulate: bool) -> FluidStack;
    fn drain_matching(&self, resource: &FluidStack, simulate: bool) -> FluidStack;
}

/// Resolves the `FluidHandler` exposed by the block at `pos` on `side`.
#[must_use]
pub fn fluid_handler_at(
    world: &Arc<World>,
    pos: &BlockPos,
    side: Option<BlockDirection>,
) -> Option<Arc<dyn FluidHandler>> {
    let be = world.get_block_entity(pos)?;
    if let Some(connector) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        crate::mods::simulated::docking_connector::DockingConnectorBlockEntity,
    >(&be)
    {
        return Some(connector.fluid_handler(world));
    }
    if let Some(t) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        tank::FluidTankBlockEntity,
    >(&be)
    {
        return Some(t.fluid_handler(world));
    }
    if let Some(drain) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        processing::ItemDrainBlockEntity,
    >(&be)
    {
        if side == Some(BlockDirection::Up) {
            return None;
        }
        return Some(drain.fluid_handler(world));
    }
    if let Some(spout) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        processing::SpoutBlockEntity,
    >(&be)
    {
        if side == Some(BlockDirection::Down) {
            return None;
        }
        return Some(spout.fluid_handler(world));
    }
    if let Some(hose) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        hose_pulley::HosePulleyBlockEntity,
    >(&be)
    {
        if let Some(s) = side
            && !hose.has_pipe_towards(world, s)
        {
            return None;
        }
        return Some(hose.fluid_handler(world));
    }
    if let Some(basin) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        crate::mods::create::kinetics::machines::basin::BasinBlockEntity,
    >(&be)
    {
        return Some(basin.fluid_handler(world));
    }
    if let Some(pfi) = crate::mods::create::logistics::inventory::downcast_block_entity::<
        crate::mods::create::contraption::psi::PortableFluidInterfaceBlockEntity,
    >(&be)
    {
        return Some(pfi.fluid_handler(world));
    }
    None
}

/// Whether `pos` exposes a fluid capability on `side` (for pipe auto-connection).
#[must_use]
pub fn has_fluid_handler_at(world: &World, pos: &BlockPos, side: BlockDirection) -> bool {
    let name = world.get_block(pos).name;
    match name {
        tank::FLUID_TANK
        | tank::CREATIVE_FLUID_TANK
        | "create:basin"
        | crate::mods::create::contraption::psi::PORTABLE_FLUID_INTERFACE => true,
        processing::ITEM_DRAIN => side != BlockDirection::Up,
        processing::SPOUT => side != BlockDirection::Down,
        hose_pulley::HOSE_PULLEY => {
            hose_pulley::pipe_side_of(world.get_block_state_id(pos)) == Some(side)
        }
        _ => false,
    }
}

/// `GenericItemEmptying.emptyItem`: returns `(FluidStack, remainder_item)` for
/// buckets, potions, and `create:emptying` recipes.
#[must_use]
pub fn fluid_from_item(stack: &ItemStack) -> Option<(FluidStack, ItemStack)> {
    if stack.is_empty() {
        return None;
    }
    // 1. Check `create:emptying` recipes (honey_bottle, builders_tea, etc.).
    for recipe in mods::all_processing_recipes() {
        if recipe.kind != "create:emptying" || recipe.ingredients.is_empty() {
            continue;
        }
        if recipe.ingredients[0].contains(&stack.item)
            && let Some(fluid_res) = recipe.fluid_results.first()
        {
            let out_item = recipe
                .results
                .first()
                .map_or_else(|| ItemStack::EMPTY.clone(), |(s, _)| s.clone());
            return Some((FluidStack::new(fluid_res.id, fluid_res.amount), out_item));
        }
    }
    // 2. Vanilla & Create buckets / water bottle.
    let (fluid_id, amount, container) = match stack.item.registry_key {
        "water_bucket" | "minecraft:water_bucket" => ("minecraft:water", 1000, &Item::BUCKET),
        "lava_bucket" | "minecraft:lava_bucket" => ("minecraft:lava", 1000, &Item::BUCKET),
        "milk_bucket" | "minecraft:milk_bucket" => ("minecraft:milk", 1000, &Item::BUCKET),
        "create:honey_bucket" => ("create:honey", 1000, &Item::BUCKET),
        "create:chocolate_bucket" => ("create:chocolate", 1000, &Item::BUCKET),
        "potion" | "minecraft:potion" => ("minecraft:water", 250, &Item::GLASS_BOTTLE),
        _ => return None,
    };
    Some((
        FluidStack::new(fluid_id, amount),
        ItemStack::new(1, container),
    ))
}

/// `FillingBySpout` / `GenericItemFilling`: returns `(result_item, fluid_consumed)`
/// for filling 1 item from `available`.
#[must_use]
pub fn fill_item_with_fluid(item: &ItemStack, available: &FluidStack) -> Option<(ItemStack, i32)> {
    if item.is_empty() || available.is_empty() {
        return None;
    }
    // 1. `create:filling` recipes.
    for recipe in mods::all_processing_recipes() {
        if recipe.kind != "create:filling"
            || recipe.ingredients.is_empty()
            || recipe.fluid_ingredients.is_empty()
        {
            continue;
        }
        if recipe.ingredients[0].contains(&item.item)
            && available.matches_ingredient(&recipe.fluid_ingredients[0])
            && let Some((out_stack, _)) = recipe.results.first()
        {
            return Some((out_stack.clone(), recipe.fluid_ingredients[0].amount));
        }
    }
    // 2. Vanilla & Create buckets / glass bottle fallback.
    let fluid = canonical_fluid(&available.id);
    if item.item.id == Item::BUCKET.id && available.amount >= 1000 {
        let bucket = match fluid {
            "minecraft:water" => Some(&Item::WATER_BUCKET),
            "minecraft:lava" => Some(&Item::LAVA_BUCKET),
            "minecraft:milk" => Some(&Item::MILK_BUCKET),
            "create:honey" => Item::from_registry_key("create:honey_bucket"),
            "create:chocolate" => Item::from_registry_key("create:chocolate_bucket"),
            _ => None,
        };
        if let Some(bucket_item) = bucket {
            return Some((ItemStack::new(1, bucket_item), 1000));
        }
    }
    if item.item.id == Item::GLASS_BOTTLE.id && available.amount >= 250 {
        let bottle = match fluid {
            "minecraft:water" => Some(&Item::POTION),
            "create:honey" => Some(&Item::HONEY_BOTTLE),
            "create:tea" => Item::from_registry_key("create:builders_tea"),
            _ => None,
        };
        if let Some(bottle_item) = bottle {
            return Some((ItemStack::new(1, bottle_item), 250));
        }
    }
    None
}

/// Maps a fluid source block in the world to its fluid ID.
#[must_use]
pub fn source_fluid_at(world: &World, pos: &BlockPos) -> Option<&'static str> {
    let (block, state) = world.get_block_and_state(pos);
    if block.id == Block::WATER.id && state.id == Block::WATER.default_state.id {
        return Some("minecraft:water");
    }
    if block.id == Block::LAVA.id && state.id == Block::LAVA.default_state.id {
        return Some("minecraft:lava");
    }
    if block.name == processing::HONEY && mods::state_prop(state.id, "level") == Some("0") {
        return Some("create:honey");
    }
    if block.name == processing::CHOCOLATE && mods::state_prop(state.id, "level") == Some("0") {
        return Some("create:chocolate");
    }
    None
}

/// Resolves the block state ID for placing a 1000 mB source block of `fluid_id`.
#[must_use]
pub fn source_block_state_for(fluid_id: &str) -> Option<pumpkin_data::BlockStateId> {
    match canonical_fluid(fluid_id) {
        "minecraft:water" => Some(Block::WATER.default_state.id),
        "minecraft:lava" => Some(Block::LAVA.default_state.id),
        "create:honey" => Block::from_registry_key(processing::HONEY).map(|b| b.default_state.id),
        "create:chocolate" => {
            Block::from_registry_key(processing::CHOCOLATE).map(|b| b.default_state.id)
        }
        _ => None,
    }
}

/// Creates a fluid or steam block entity of type `kind` at `position`.
#[must_use]
pub(crate) fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        tank::FLUID_TANK => Some(Arc::new(tank::FluidTankBlockEntity::new(position, false))),
        tank::CREATIVE_FLUID_TANK => {
            Some(Arc::new(tank::FluidTankBlockEntity::new(position, true)))
        }
        pipe::FLUID_PIPE | pipe::ENCASED_FLUID_PIPE | pipe::GLASS_FLUID_PIPE => {
            Some(Arc::new(pipe::FluidPipeBlockEntity::new(position, kind)))
        }
        pipe::MECHANICAL_PUMP => Some(Arc::new(pipe::PumpBlockEntity::new(position))),
        pipe::SMART_FLUID_PIPE => Some(Arc::new(pipe::SmartFluidPipeBlockEntity::new(position))),
        pipe::FLUID_VALVE => Some(Arc::new(pipe::FluidValveBlockEntity::new(position))),
        hose_pulley::HOSE_PULLEY => {
            Some(Arc::new(hose_pulley::HosePulleyBlockEntity::new(position)))
        }
        processing::ITEM_DRAIN => Some(Arc::new(processing::ItemDrainBlockEntity::new(position))),
        processing::SPOUT => Some(Arc::new(processing::SpoutBlockEntity::new(position))),
        steam::STEAM_ENGINE => Some(Arc::new(steam::SteamEngineBlockEntity::new(position))),
        steam::POWERED_SHAFT => Some(Arc::new(steam::PoweredShaftBlockEntity::new(position))),
        steam::FLYWHEEL => Some(Arc::new(steam::FlywheelBlockEntity::new(position))),
        steam::STEAM_WHISTLE => Some(Arc::new(steam::WhistleBlockEntity::new(position))),
        _ => None,
    }
}

/// Loads a fluid or steam block entity of type `kind` from `nbt` at `position`.
#[must_use]
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        tank::FLUID_TANK => Some(Arc::new(tank::FluidTankBlockEntity::read(
            nbt, position, false,
        ))),
        tank::CREATIVE_FLUID_TANK => Some(Arc::new(tank::FluidTankBlockEntity::read(
            nbt, position, true,
        ))),
        pipe::FLUID_PIPE | pipe::ENCASED_FLUID_PIPE | pipe::GLASS_FLUID_PIPE => Some(Arc::new(
            pipe::FluidPipeBlockEntity::read(nbt, position, kind),
        )),
        pipe::MECHANICAL_PUMP => Some(Arc::new(pipe::PumpBlockEntity::read(nbt, position))),
        pipe::SMART_FLUID_PIPE => Some(Arc::new(pipe::SmartFluidPipeBlockEntity::read(
            nbt, position,
        ))),
        pipe::FLUID_VALVE => Some(Arc::new(pipe::FluidValveBlockEntity::read(nbt, position))),
        hose_pulley::HOSE_PULLEY => Some(Arc::new(hose_pulley::HosePulleyBlockEntity::read(
            nbt, position,
        ))),
        processing::ITEM_DRAIN => Some(Arc::new(processing::ItemDrainBlockEntity::read(
            nbt, position,
        ))),
        processing::SPOUT => Some(Arc::new(processing::SpoutBlockEntity::read(nbt, position))),
        steam::STEAM_ENGINE => Some(Arc::new(steam::SteamEngineBlockEntity::read(nbt, position))),
        steam::POWERED_SHAFT => Some(Arc::new(steam::PoweredShaftBlockEntity::read(
            nbt, position,
        ))),
        steam::FLYWHEEL => Some(Arc::new(steam::FlywheelBlockEntity::read(nbt, position))),
        steam::STEAM_WHISTLE => Some(Arc::new(steam::WhistleBlockEntity::read(nbt, position))),
        _ => None,
    }
}

/// Registers all Create fluid and steam blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(tank::FluidTankBlock::<false>);
    blocks.register(tank::FluidTankBlock::<true>);
    blocks.register(pipe::FluidPipeBlock);
    blocks.register(pipe::EncasedFluidPipeBlock);
    blocks.register(pipe::GlassFluidPipeBlock);
    blocks.register(pipe::MechanicalPumpBlock);
    blocks.register(pipe::SmartFluidPipeBlock);
    blocks.register(pipe::FluidValveBlock);
    blocks.register(hose_pulley::HosePulleyBlock);
    blocks.register(processing::ItemDrainBlock);
    blocks.register(processing::SpoutBlock);
    blocks.register(processing::CreateFluidBlock);
    blocks.register(steam::SteamEngineBlock);
    blocks.register(steam::PoweredShaftBlock);
    blocks.register(steam::FlywheelBlock);
    blocks.register(steam::SteamWhistleBlock);
    blocks.register(steam::SteamWhistleExtensionBlock);
}

/// Registers Create fluid bucket items (`create:honey_bucket`, `create:chocolate_bucket`).
pub fn register_items(items: &mut crate::item::registry::ItemRegistry) {
    items.register(processing::CreateBucketItem);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fluid_tank_fills_drains_and_round_trips_nbt() {
        let tank = FluidTank::new(1000);
        assert_eq!(
            tank.fill(&FluidStack::new("minecraft:water", 600), false),
            600
        );
        assert_eq!(tank.fill(&FluidStack::new("minecraft:lava", 200), false), 0);
        assert_eq!(
            tank.fill(&FluidStack::new("minecraft:flowing_water", 600), false),
            400
        );
        assert_eq!(tank.fluid().amount, 1000);
        let nbt = tank.write_nbt();
        let restored = FluidTank::new(1000);
        restored.read_nbt(&nbt);
        assert_eq!(restored.fluid(), FluidStack::new("minecraft:water", 1000));
        let drained = restored.drain(250, false);
        assert_eq!(drained, FluidStack::new("minecraft:water", 250));
        assert_eq!(restored.fluid().amount, 750);
    }
}
