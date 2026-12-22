//! Offroad's borehead bearing: a kinetic block that mines.
//!
//! It takes the rock cutting wheels and storage in front of it into a
//! contraption and turns them at a fraction of its network's speed. The
//! mining is Offroad's `MultiMiningServerManager`: every block under a
//! wheel's search box gains progress by the bearing's breaking speed until
//! it breaks, its drops going into the contraption's mounted storage; when
//! nothing fits the bearing stalls until the storage has room again. A
//! click on a running bearing winds it down to where it was assembled and
//! places it back. `O:` is `dev.ryanhcode.offroad.content.blocks.borehead_bearing`
//! and `dev.ryanhcode.offroad.handlers`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rand::seq::SliceRandom;
use rustc_hash::FxHashMap;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, UseWithItemArgs};
use crate::entity::EntityBase;
use crate::mods::create::contraption;
use crate::mods::create::contraption::propeller::{SLOWDOWN_SCALE, Slowdown};
use crate::mods::create::kinetics::{
    self, KineticCell, KineticData, KineticEntity, SequencerInstructions, breaking,
};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;
use crate::world::sublevel::send_mod_payload;

/// `OffroadLang`: why a borehead cannot assemble.
pub const NO_CUTTING_WHEELS: &str =
    "Attached structure does not include any Rock Cutting Wheels: a minimum of one is required.";
pub const NO_INVENTORY: &str = "Attached structure does not include any inventory blocks.";
/// `OffroadTags.Blocks`.
const SUPER_EFFECTIVE: &str = "offroad:borehead_super_effective";
const EFFECTIVE: &str = "offroad:borehead_effective";

/// `OffroadStress.setImpact(8)`: the bearing's impact per wheel it mines with.
const STRESS_IMPACT: f32 = 8.0;
/// `OffroadBlockConfigs` defaults: `boreheadBearingSearchRadius`,
/// `boreheadBearingStallRecoveryTicks`, `boreheadBearingStallingEnabled` and
/// `boreheadBearingRotationDivisor`.
const SEARCH_RADIUS: f64 = 1.5;
const STALL_RECOVERY_TICKS: i32 = 10;
const STALLING_ENABLED: bool = true;
const ROTATION_DIVISOR: f32 = 4.0;
/// `updateSpeed`: what a wheel adds to the mass the speed lerps by, and
/// the least wheels that mass counts.
const MASS_PER_WHEEL: f32 = 5.0;
const LEAST_WHEELS: usize = 10;
/// `updateMiningBlocks`: the speed a bearing must turn at to mine.
const MINING_SPEED: f32 = 0.1;
/// `CKinetics.maxRotationSpeed`, in `getBreakingSpeed`.
const MAX_ROTATION_SPEED: f32 = 256.0;
/// `MultiMiningServerManager.BlockBreakingData`: the ticks a block waits
/// for a supplier before its progress is dropped, the ticks before its
/// progress starts, and the progress it breaks at.
const MAX_TIMEOUT: f32 = 20.0;
const START_DELAY: f32 = 5.0;
const BREAK_PROGRESS: f32 = 10.0;
/// `getLazyTickRate`: every so many ticks the clients hear the bearing.
const SYNC_TICKS: u32 = 3;
/// `startDisassemblySlowdown`'s least wheels, for the slowdown's length.
const LEAST_WHEELS_SLOWDOWN: usize = 12;

/// How many borehead bearings are loaded; none means the mining has nothing to do.
static LOADED: AtomicU32 = AtomicU32::new(0);

/// `MultiMiningServerManager`, one per world: the blocks being mined.
pub(crate) struct MultiMining {
    /// `-MultiMiningServerManager.MULTIMINING_IDS`: the breaker id the
    /// clients draw the cracks by, made once the world is.
    pub(crate) breaking_id: i32,
    breaking: FxHashMap<BlockPos, BreakingData>,
}

impl MultiMining {
    /// A manager for a new world, with its breaker id from Create's.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            breaking_id: -breaking::next_breaker_id(),
            breaking: FxHashMap::default(),
        }
    }
}

/// `BlockBreakingData`: one block's progress, and the bearings mining it.
struct BreakingData {
    suppliers: Vec<BlockPos>,
    timeout_ticks: f32,
    destroy_progress: f32,
    last_supplier: Option<BlockPos>,
}

/// `MultiminingDataTickResult`.
enum Mined {
    Continue,
    Stop,
    Broken,
}

impl BreakingData {
    fn add_supplier(&mut self, supplier: BlockPos) {
        if !self.suppliers.contains(&supplier) {
            self.suppliers.push(supplier);
        }
        self.timeout_ticks = 0.0;
    }

    fn clear(&mut self) {
        self.suppliers.clear();
    }

    /// `getDestroyProgressByted`: the whole progress the clients hear of.
    const fn progress_byte(&self) -> i8 {
        self.destroy_progress as i8
    }

    /// `BlockBreakingData.tick`.
    fn tick(&mut self, world: &Arc<World>, pos: &BlockPos) -> Mined {
        self.timeout_ticks += 1.0;
        if self.timeout_ticks > MAX_TIMEOUT {
            self.clear();
            return Mined::Stop;
        }
        self.suppliers
            .retain(|at| bearing_at(world, at).is_some_and(|bearing| bearing.active()));
        if self.suppliers.is_empty() {
            self.clear();
            return Mined::Stop;
        }
        self.last_supplier = Some(self.suppliers[0]);
        let (block, state) = world.get_block_and_state(pos);
        if state.is_air() || !breaking::is_breakable(block, state) {
            self.clear();
            return Mined::Stop;
        }
        if self.timeout_ticks >= START_DELAY {
            return Mined::Continue;
        }
        let mut speed = 0.0f32;
        for at in &self.suppliers {
            if let Some(bearing) = bearing_at(world, at) {
                speed += bearing.breaking_speed(block).abs();
            }
        }
        speed /= self.suppliers.len() as f32;
        self.destroy_progress += speed / state.hardness;
        if self.destroy_progress < BREAK_PROGRESS {
            return Mined::Continue;
        }
        // The suppliers take the drops in a random order.
        self.suppliers.shuffle(&mut rand::rng());
        let at = pos.to_centered_f64();
        let suppliers = std::mem::take(&mut self.suppliers);
        breaking::destroy_block_as(world, *pos, 1.0, &mut |mut stack| {
            for supplier in &suppliers {
                if let Some(bearing) = bearing_at(world, supplier) {
                    bearing.item_callback(&mut stack);
                }
                if stack.is_empty() {
                    break;
                }
            }
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::new(0.0, 0.0, 0.0), stack);
            }
        });
        Mined::Broken
    }
}

impl MultiMining {
    /// `addOrRefreshPos`: the bearing at `supplier` mines `pos` from now on.
    fn add_or_refresh(&mut self, pos: BlockPos, supplier: BlockPos) {
        if let Some(data) = self.breaking.get_mut(&pos) {
            data.add_supplier(supplier);
            return;
        }
        let mut data = BreakingData {
            suppliers: Vec::new(),
            timeout_ticks: 0.0,
            destroy_progress: 0.0,
            last_supplier: None,
        };
        data.add_supplier(supplier);
        self.breaking.insert(pos, data);
    }

    /// `handleTicking`: every block gains progress by its suppliers' speed
    /// until it breaks; the clients tracking each supplier's chunk hear of
    /// the progress that changed, and of a block given up.
    fn tick(&mut self, world: &Arc<World>) {
        let positions: Vec<BlockPos> = self.breaking.keys().copied().collect();
        let mut told: FxHashMap<BlockPos, Vec<(BlockPos, i8)>> = FxHashMap::default();
        for pos in positions {
            let Some(data) = self.breaking.get_mut(&pos) else {
                continue;
            };
            let before = data.progress_byte();
            let mined = data.tick(world, &pos);
            let after = data.progress_byte();
            let supplier = data.last_supplier;
            match mined {
                Mined::Continue => {
                    if before != after
                        && let Some(supplier) = supplier
                    {
                        told.entry(supplier).or_default().push((pos, after));
                    }
                }
                Mined::Broken => {
                    self.breaking.remove(&pos);
                }
                Mined::Stop => {
                    self.breaking.remove(&pos);
                    // `setDestroyProgress(-1)`: the client drops its cracks.
                    if let Some(supplier) = supplier {
                        told.entry(supplier).or_default().push((pos, -1));
                    }
                }
            }
        }
        for (supplier, entries) in told {
            self.tell(world, supplier, &entries);
        }
    }

    /// `addSyncingData` over `sendTrackingData`: one packet per supplier,
    /// to whoever tracks its chunk.
    fn tell(&self, world: &Arc<World>, supplier: BlockPos, entries: &[(BlockPos, i8)]) {
        let data = sync_packet(self.breaking_id, entries);
        let chunk = supplier.chunk_position();
        let players = world.players.load();
        for player in players.iter() {
            if player
                .watched_section
                .load()
                .is_within_distance(chunk.x, chunk.y)
            {
                send_mod_payload(player, super::BOREHEAD_SYNC_BLOCKS, &data);
            }
        }
    }
}

/// `ClientboundMultiMiningSync.write`: the breaker id, the count, and each
/// block with a flag saying it is done, or its progress as a byte.
fn sync_packet(breaking_id: i32, entries: &[(BlockPos, i8)]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + entries.len() * 10);
    buf.extend_from_slice(&breaking_id.to_be_bytes());
    buf.extend_from_slice(&(entries.len() as i32).to_be_bytes());
    for (pos, progress) in entries {
        buf.extend_from_slice(&pos.as_long().to_be_bytes());
        buf.push(u8::from(*progress < 0));
        if *progress >= 0 {
            buf.push(*progress as u8);
        }
    }
    buf
}

/// The borehead bearing at `position`, if any.
#[must_use]
pub fn bearing_at(world: &World, position: &BlockPos) -> Option<Arc<BoreheadBearingBlockEntity>> {
    let entity = world.get_block_entity(position)?;
    Arc::downcast::<BoreheadBearingBlockEntity>(entity).ok()
}

/// `RockCuttingWheelActor.tick`: the wheel asks its bearing for an index
/// the first time, and then tells it where it rolls.
pub(crate) fn wheel_tick(
    world: &Arc<World>,
    controller: BlockPos,
    index: &mut Option<usize>,
    rolls_at: Vector3<f64>,
) {
    let Some(bearing) = bearing_at(world, &controller) else {
        return;
    };
    if index.is_none() {
        *index = bearing.request_index();
    }
    let Some(index) = *index else {
        return;
    };
    if bearing.speed().abs() > MINING_SPEED && !bearing.stalled() {
        bearing.update_position(index, rolls_at);
    }
}

/// `IControlContraption`: whether `entity` is a borehead bearing.
pub(crate) fn is_controller(entity: &dyn BlockEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<BoreheadBearingBlockEntity>()
        .is_some()
}

/// `IControlContraption.attach`.
pub(crate) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<contraption::entity::ControlledContraptionEntity>,
) {
    if let Some(bearing) = entity.as_any().downcast_ref::<BoreheadBearingBlockEntity>() {
        bearing.attach(world, contraption);
    }
}

/// `IControlContraption.isAttachedTo`.
pub(crate) fn holds(
    entity: &dyn BlockEntity,
    contraption: &contraption::entity::ControlledContraptionEntity,
) -> bool {
    entity
        .as_any()
        .downcast_ref::<BoreheadBearingBlockEntity>()
        .is_some_and(|bearing| {
            bearing.held_contraption().is_some_and(|held| {
                std::ptr::eq(
                    Arc::as_ptr(&held),
                    std::ptr::from_ref::<contraption::entity::ControlledContraptionEntity>(
                        contraption,
                    ),
                )
            })
        })
}

/// `BoreheadBearingBlockEntity`: a mechanical bearing that mines.
pub struct BoreheadBearingBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    /// `angle`, in degrees.
    angle: Mutex<f32>,
    /// `rotationSpeed`, in degrees a tick.
    rotation_speed: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    /// `movedContraption`.
    contraption: Mutex<Option<Arc<contraption::entity::ControlledContraptionEntity>>>,
    /// `lastException`, as its message.
    last_exception: Mutex<Option<String>>,
    sequenced_angle_limit: Mutex<f64>,
    /// `initialized`: the wheels have their places.
    initialized: AtomicBool,
    stalled: AtomicBool,
    /// `stalledRecoveryTimer`.
    stall_recovery: AtomicI32,
    /// `disassemblySlowdown`.
    slowing_down: AtomicBool,
    slowdown: Mutex<Slowdown>,
    /// `centerMiningPositions`: where each wheel rolls, in the world.
    centres: Mutex<Vec<Vector3<f64>>>,
    next_index: Mutex<usize>,
    /// `visitedPositions`: the blocks this tick told the manager of.
    visited: Mutex<Vec<BlockPos>>,
    sync_countdown: AtomicU32,
}

impl Drop for BoreheadBearingBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl BoreheadBearingBlockEntity {
    /// A fresh bearing at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        let lock = || Mutex::new(0.0);
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            angle: lock(),
            rotation_speed: lock(),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            contraption: Mutex::new(None),
            last_exception: Mutex::new(None),
            sequenced_angle_limit: Mutex::new(-1.0),
            initialized: AtomicBool::new(false),
            stalled: AtomicBool::new(false),
            stall_recovery: AtomicI32::new(0),
            slowing_down: AtomicBool::new(false),
            slowdown: Mutex::new(Slowdown::default()),
            centres: Mutex::new(Vec::new()),
            next_index: Mutex::new(0),
            visited: Mutex::new(Vec::new()),
            sync_countdown: AtomicU32::new(0),
        }
    }

    /// `read`: the bearing as its NBT keeps it.
    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let bearing = Self::new(position);
        *bearing.lock_kinetic() = kinetics::read_nbt(nbt);
        *bearing.angle() = nbt.get_float("Angle").unwrap_or(0.0);
        *bearing.rotation_speed() = nbt.get_float("RotationSpeed").unwrap_or(0.0);
        bearing
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        *bearing
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            contraption::read_assembly_exception(nbt);
        *bearing
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_double("SequencedAngleLimit").unwrap_or(-1.0);
        bearing.initialized.store(
            nbt.get_bool("ContraptionInitialized").unwrap_or(false),
            Ordering::Relaxed,
        );
        bearing
            .stalled
            .store(nbt.get_bool("Stalled").unwrap_or(false), Ordering::Relaxed);
        bearing.stall_recovery.store(
            nbt.get_int("StalledRecoveryTimer").unwrap_or(0),
            Ordering::Relaxed,
        );
        if nbt.get_bool("DisassemblySlowdown").unwrap_or(false)
            && let Some(slowdown) = Slowdown::read_nbt(nbt)
        {
            *bearing
                .slowdown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = slowdown;
            bearing.slowing_down.store(true, Ordering::Relaxed);
        }
        if bearing.initialized.load(Ordering::Relaxed) {
            let count = nbt.get_int("OriginPositionSize").unwrap_or(0).max(0) as usize;
            let mut centres = vec![Vector3::new(0.0, 0.0, 0.0); count];
            for tag in nbt.get_list("OriginPositions").unwrap_or(&[]) {
                let NbtTag::Compound(tag) = tag else {
                    continue;
                };
                if let Ok(index) = usize::try_from(tag.get_int("indexPosition").unwrap_or(0))
                    && let Some(centre) = centres.get_mut(index)
                {
                    *centre = Vector3::new(
                        tag.get_double("x").unwrap_or(0.0),
                        tag.get_double("y").unwrap_or(0.0),
                        tag.get_double("z").unwrap_or(0.0),
                    );
                }
            }
            *bearing
                .centres
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = centres;
            *bearing
                .next_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                nbt.get_int("NextAvailableIndex").unwrap_or(0).max(0) as usize;
        }
        bearing
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn angle(&self) -> MutexGuard<'_, f32> {
        self.angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rotation_speed(&self) -> MutexGuard<'_, f32> {
        self.rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn contraption(&self) -> Option<Arc<contraption::entity::ControlledContraptionEntity>> {
        self.contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The contraption this bearing turns, while it runs.
    #[must_use]
    pub fn held_contraption(
        &self,
    ) -> Option<Arc<contraption::entity::ControlledContraptionEntity>> {
        self.contraption()
    }

    fn facing(&self, world: &Arc<World>) -> Option<BlockDirection> {
        contraption::facing_of(world.get_block_state_id(&self.position))
    }

    /// `isRunning`.
    #[must_use]
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// `getSpeed`: the network's, 0 while over-stressed.
    fn speed(&self) -> f32 {
        let data = self.lock_kinetic();
        if data.over_stressed { 0.0 } else { data.speed }
    }

    /// `isStalled`: the storage is full, or was until the recovery is over.
    #[must_use]
    pub fn stalled(&self) -> bool {
        self.stalled.load(Ordering::Relaxed) || self.stall_recovery.load(Ordering::Relaxed) > 0
    }

    /// `isSlowingDown`.
    fn slowing_down(&self) -> bool {
        self.slowing_down.load(Ordering::Relaxed)
    }

    /// `isActive`: mining is on.
    #[must_use]
    pub fn active(&self) -> bool {
        self.initialized.load(Ordering::Relaxed)
            && self.speed() != 0.0
            && !self.slowing_down()
            && !self.stalled()
    }

    /// `getRockCuttingAmount`.
    fn wheels(&self, least: usize) -> usize {
        self.centres
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
            .max(least)
    }

    /// `getBreakingSpeed`: by the block's tag and the bearing's turn,
    /// slower the more blocks it mines at once.
    fn breaking_speed(&self, block: &Block) -> f32 {
        if !self.active() {
            return 0.0;
        }
        let multiplier = if mods::block_has_tag(block, SUPER_EFFECTIVE) {
            100.0
        } else if mods::block_has_tag(block, EFFECTIVE) {
            10.0
        } else {
            5.0
        };
        let turn = *self.rotation_speed();
        let mut speed = (turn.abs() * multiplier / 100.0).clamp(0.01, 16.0);
        let visited = self
            .visited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len() as f32;
        if visited != 0.0 {
            let inverse = self.speed().abs() / MAX_ROTATION_SPEED;
            let blocks = visited / 50.0;
            speed /= (blocks * inverse).max(1.0);
        }
        speed
    }

    /// `itemCallback`: a mined stack goes into the contraption's storage;
    /// with nothing fitting, the bearing stalls.
    fn item_callback(&self, stack: &mut ItemStack) {
        let Some(contraption) = self.contraption() else {
            return;
        };
        let count = stack.item_count;
        let left = contraption.store_drops(stack.clone());
        let inserted = count.saturating_sub(left.item_count);
        if inserted == 0 && STALLING_ENABLED {
            self.stalled.store(true, Ordering::Relaxed);
        } else {
            *stack = left;
        }
    }

    /// `startUnstalling`: the storage has room again; a moment, then mining.
    fn start_unstalling(&self) {
        if self.stalled.load(Ordering::Relaxed) {
            self.stalled.store(false, Ordering::Relaxed);
            self.stall_recovery
                .store(STALL_RECOVERY_TICKS, Ordering::Relaxed);
        }
    }

    /// `requestNewIndexAndIncrement`.
    fn request_index(&self) -> Option<usize> {
        let count = self
            .centres
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        let mut next = self
            .next_index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (*next < count).then(|| {
            let index = *next;
            *next += 1;
            index
        })
    }

    /// `updatePosition`.
    fn update_position(&self, index: usize, at: Vector3<f64>) {
        let mut centres = self
            .centres
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(centre) = centres.get_mut(index) {
            *centre = at;
        }
    }

    /// `resetCenterMiningInfo`.
    fn reset_centres(&self, wheels: usize) {
        *self
            .centres
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            vec![Vector3::new(0.0, 0.0, 0.0); wheels];
        *self
            .next_index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0;
        self.visited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// `updateSpeed`: the contraption's turn follows the network's at a
    /// fraction, by a mass of its wheels; while winding down it follows
    /// the slowdown, and the contraption goes back once it has stopped.
    fn update_speed(&self, world: &Arc<World>) {
        if self.slowing_down() {
            let mut slowdown = self
                .slowdown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slowdown.step_goal() {
                drop(slowdown);
                self.disassemble(world);
                return;
            }
            *self.rotation_speed() = slowdown.speed();
            *self.angle() = slowdown.angle();
            return;
        }
        let speed = self.speed();
        let mut target = speed * 360.0 / 60.0 / 20.0 / ROTATION_DIVISOR;
        let wheels = self.wheels(LEAST_WHEELS) as f32;
        let mut mass = wheels * MASS_PER_WHEEL;
        if self.stalled() {
            target /= 4.0;
            mass = wheels;
        } else if speed == 0.0 {
            target = 0.0;
            mass = wheels;
        }
        let mut rotation_speed = self.rotation_speed();
        if rotation_speed.abs() <= 0.05 && speed == 0.0 {
            *rotation_speed = 0.0;
            return;
        }
        *rotation_speed += (target - *rotation_speed) / mass;
    }

    /// `updateMiningBlocks`: every breakable block under a wheel's search
    /// box goes to the manager; a stall recovery that ends is told.
    fn update_mining_blocks(&self, world: &Arc<World>) {
        let before = self.stall_recovery.load(Ordering::Relaxed);
        if before > 0 {
            self.stall_recovery.store(before - 1, Ordering::Relaxed);
            if before - 1 == 0 {
                self.tell(world);
            }
        }
        // Stalled with room again: the Java's storage un-stalls the bearing
        // as a player takes from it; room is room, whoever made it.
        if self.stalled.load(Ordering::Relaxed)
            && self
                .contraption()
                .is_some_and(|contraption| contraption.storage_has_room())
        {
            self.start_unstalling();
        }
        if !self.active() || self.speed().abs() <= MINING_SPEED {
            return;
        }
        let centres = self
            .centres
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut visited = Vec::new();
        {
            let mut mining = world
                .multi_mining
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for centre in &centres {
                let span = SEARCH_RADIUS * 2.0;
                let (low, high) = (
                    Vector3::new(centre.x - span, centre.y - span, centre.z - span),
                    Vector3::new(centre.x + span, centre.y + span, centre.z + span),
                );
                for x in low.x.floor() as i32..=high.x.ceil() as i32 {
                    for z in low.z.floor() as i32..=high.z.ceil() as i32 {
                        for y in low.y.floor() as i32..=high.y.ceil() as i32 {
                            if !in_search_box(x, y, z, centre) {
                                continue;
                            }
                            let at = BlockPos::new(x, y, z);
                            let (block, state) = world.get_block_and_state(&at);
                            if breaking::is_breakable(block, state)
                                && state.get_block_collision_shapes().next().is_some()
                            {
                                mining.add_or_refresh(at, self.position);
                                visited.push(at);
                            }
                        }
                    }
                }
            }
        }
        *self
            .visited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = visited;
    }

    /// `assemble`: gathers the wheels and storage in front of the bearing
    /// into an `offroad:borehead_contraption_entity`.
    fn assemble(&self, world: &Arc<World>) {
        let Some(facing) = self.facing(world) else {
            return;
        };
        let anchor = self.position.offset(facing.to_offset());
        let assembled =
            contraption::gather::search(world, anchor.0, self.position.0).and_then(|gathered| {
                gathered.map_or(Ok(None), |gathered| {
                    contraption::entity::ControlledContraptionEntity::assemble_kind(
                        world,
                        self.position,
                        anchor,
                        facing,
                        &gathered,
                        0,
                        contraption::entity::ContraptionKind::BoreheadBearing,
                    )
                })
            });
        let exception = match assembled {
            Ok(Some(entity)) => {
                *self
                    .contraption
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(entity);
                None
            }
            Ok(None) => None,
            Err(message) => Some(message),
        };
        let failed = exception.is_some() || self.contraption().is_none();
        *self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = exception;
        if failed {
            self.tell(world);
            return;
        }
        play_named_sound(
            world,
            "create:contraption_assemble",
            pumpkin_data::sound::SoundCategory::Blocks,
            &self.position.0.to_f64(),
            1.0,
            1.0,
            None,
        );
        self.running.store(true, Ordering::Relaxed);
        *self.angle() = 0.0;
        *self.rotation_speed() = 0.0;
        self.initialize_contraption();
        self.tell(world);
    }

    /// `initializeContraption`: a place per rock cutting wheel on the
    /// contraption, which the wheels fill in as they ask for indices.
    fn initialize_contraption(&self) {
        if self.initialized.load(Ordering::Relaxed) {
            return;
        }
        let Some(contraption) = self.contraption() else {
            return;
        };
        self.reset_centres(contraption.count_blocks(super::ROCK_CUTTING_WHEEL));
        self.initialized.store(true, Ordering::Relaxed);
    }

    /// `disassemble`: the contraption goes back where it was assembled.
    fn disassemble(&self, world: &Arc<World>) {
        self.assemble_next_tick.store(false, Ordering::Relaxed);
        let contraption = self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(contraption) = contraption.filter(|_| self.running()) {
            *self.angle() = 0.0;
            self.apply_rotation(world, &contraption);
            contraption.disassemble(world);
            play_named_sound(
                world,
                "create:contraption_disassemble",
                pumpkin_data::sound::SoundCategory::Blocks,
                &self.position.0.to_f64(),
                1.0,
                1.0,
                None,
            );
        }
        self.running.store(false, Ordering::Relaxed);
        self.reset_centres(0);
        self.initialized.store(false, Ordering::Relaxed);
        self.stalled.store(false, Ordering::Relaxed);
        self.slowing_down.store(false, Ordering::Relaxed);
        self.tell(world);
    }

    /// `attach`: a contraption that found its bearing again is held and
    /// turned from here on.
    fn attach(
        &self,
        world: &Arc<World>,
        contraption: &Arc<contraption::entity::ControlledContraptionEntity>,
    ) {
        if contraption.kind() != contraption::entity::ContraptionKind::BoreheadBearing {
            return;
        }
        let Some(facing) = self.facing(world) else {
            return;
        };
        let anchor = self.position.offset(facing.to_offset());
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(contraption));
        contraption.set_position(anchor.0.to_f64());
        self.running.store(true, Ordering::Relaxed);
        self.initialize_contraption();
        self.tell(world);
    }

    /// `applyRotation`.
    fn apply_rotation(
        &self,
        world: &Arc<World>,
        contraption: &contraption::entity::ControlledContraptionEntity,
    ) {
        contraption.set_angle(*self.angle());
        if let Some(facing) = self.facing(world) {
            contraption.set_rotation_axis(facing.to_axis());
        }
    }

    /// `startDisassemblySlowdown`: a click winds the contraption down to
    /// its assembled angle, the longer the more wheels it has.
    fn start_disassembly_slowdown(&self, world: &Arc<World>) {
        if self.slowing_down() {
            return;
        }
        let Some(contraption) = self.contraption() else {
            return;
        };
        let wheels = self.wheels(LEAST_WHEELS_SLOWDOWN) as f32;
        self.slowdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generate(
                1.0 + SLOWDOWN_SCALE * (wheels * wheels),
                *self.angle(),
                *self.rotation_speed(),
                contraption.symmetry_angle(),
            );
        self.slowing_down.store(true, Ordering::Relaxed);
        self.tell(world);
    }

    /// `sendData`.
    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `getAngularSpeed`: the contraption's own turn, or the slowdown's
    /// a tick on while the main tick winds down.
    fn angular_speed(&self) -> f32 {
        if self.slowing_down() {
            self.slowdown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .speed_at(1.0)
        } else {
            *self.rotation_speed()
        }
    }

    /// `write`: what server and client alike hear.
    fn write_common(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Running", self.running());
        nbt.put_float("Angle", *self.angle());
        nbt.put_float("RotationSpeed", *self.rotation_speed());
        let limit = *self
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if limit >= 0.0 {
            nbt.put_double("SequencedAngleLimit", limit);
        }
        let exc = self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        contraption::write_assembly_exception(nbt, exc.as_deref());
        let slowing = self.slowing_down();
        nbt.put_bool("DisassemblySlowdown", slowing);
        if slowing {
            self.slowdown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write_nbt(nbt);
        }
        nbt.put_bool(
            "ContraptionInitialized",
            self.initialized.load(Ordering::Relaxed),
        );
        nbt.put_bool("Stalled", self.stalled.load(Ordering::Relaxed));
        nbt.put_int(
            "StalledRecoveryTimer",
            self.stall_recovery.load(Ordering::Relaxed),
        );
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }
}

/// `updateMiningBlocks`'s test: whether the block at `x, y, z` lies within
/// the box the wheel at `centre` searches, a box of the search radius with
/// corners rounded by one block.
fn in_search_box(x: i32, y: i32, z: i32, centre: &Vector3<f64>) -> bool {
    let local = |at: i32, centre: f64| (f64::from(at) + 0.5 - centre).abs() - SEARCH_RADIUS + 1.0;
    let point = Vector3::new(local(x, centre.x), local(y, centre.y), local(z, centre.z));
    let outside = Vector3::new(point.x.max(0.0), point.y.max(0.0), point.z.max(0.0)).length();
    let inside = point.x.max(point.y.max(point.z)).min(0.0);
    outside + inside <= 1.0
}

impl KineticEntity for BoreheadBearingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `calculateStressApplied`: the impact per wheel, one at least.
    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT * self.wheels(1) as f32
    }

    /// `RotationPropagatorMixin`: a bearing with a source turns the shafts
    /// towards its negative faces the other way.
    fn shaft_modifier(
        &self,
        _world: &Arc<World>,
        _entity: &Arc<dyn BlockEntity>,
        face: BlockDirection,
    ) -> f32 {
        let offset = face.to_offset();
        (offset.x + offset.y + offset.z) as f32
    }

    /// `onSpeedChanged`: the bearing assembles next tick, and reversing
    /// rounds the angle and stops the actors.
    fn speed_changed(&self, world: &Arc<World>, previous: f32) {
        self.assemble_next_tick.store(true, Ordering::Relaxed);
        *self
            .sequenced_angle_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = -1.0;
        let data = kinetics::data_at(world, &self.position);
        let current = data.map_or(0.0, |data| data.speed);
        if let Some(contraption) = self.contraption()
            && previous != 0.0
            && previous.signum() != current.signum()
        {
            if !contraption.is_stalled() {
                let mut angle = self.angle();
                *angle = angle.round();
                drop(angle);
                self.apply_rotation(world, &contraption);
            }
            contraption.stop(world);
        }
        if let Some(sequence) = data.and_then(|data| data.sequence)
            && sequence.instruction == SequencerInstructions::TurnAngle
        {
            *self
                .sequenced_angle_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                sequence.effective_value(current);
        }
    }
}

impl BlockEntity for BoreheadBearingBlockEntity {
    /// `BoreheadBearingBlockEntity.tick` over `MechanicalBearingBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        self.update_speed(world);
        let attend = {
            let mut data = self.lock_kinetic();
            kinetics::blocks::count_down(&mut data, false)
        };
        if attend {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let stopped = kinetics::data_at(world, &self.position)
            .is_none_or(|data| data.speed == 0.0 || data.over_stressed);
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            if self.running() {
                // No movement mode of its own: a running borehead keeps its
                // contraption until it is clicked or wrenched.
                if stopped && self.contraption().is_none() {
                    self.disassemble(world);
                    return;
                }
            } else if !stopped {
                self.assemble(world);
            }
        }
        if !self.running() {
            return;
        }
        if self
            .contraption()
            .as_ref()
            .is_some_and(|contraption| contraption.get_entity().is_removed())
        {
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        let held = self.contraption();
        if held.is_none() {
            *self.angle() = 0.0;
            *self.rotation_speed() = 0.0;
            self.slowing_down.store(false, Ordering::Relaxed);
            return;
        }
        if held
            .as_ref()
            .is_some_and(|contraption| !contraption.is_stalled())
        {
            let mut angular = self.angular_speed();
            let mut limit = self
                .sequenced_angle_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *limit >= 0.0 {
                angular = f64::from(angular).clamp(-*limit, *limit) as f32;
                *limit = (*limit - f64::from(angular.abs())).max(0.0);
            }
            let mut angle = self.angle();
            *angle = (*angle + angular) % 360.0;
        }
        if let Some(contraption) = &held {
            self.apply_rotation(world, contraption);
        }
        self.update_mining_blocks(world);
        // `lazyTick`: every so many ticks clients hear the bearing.
        if self.sync_countdown.fetch_add(1, Ordering::Relaxed) >= SYNC_TICKS - 1 {
            self.sync_countdown.store(0, Ordering::Relaxed);
            self.tell(world);
        }
    }

    /// `remove`: the contraption goes back where it was assembled.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disassemble(world);
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_common(nbt);
        if !self.initialized.load(Ordering::Relaxed) {
            return;
        }
        let centres = self
            .centres
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("OriginPositionSize", centres.len() as i32);
        let origins = centres
            .iter()
            .enumerate()
            .map(|(index, centre)| {
                let mut tag = NbtCompound::new();
                tag.put_double("x", centre.x);
                tag.put_double("y", centre.y);
                tag.put_double("z", centre.z);
                tag.put_int("indexPosition", index as i32);
                NbtTag::Compound(tag)
            })
            .collect();
        nbt.put_list("OriginPositions", origins);
        nbt.put_int(
            "NextAvailableIndex",
            *self
                .next_index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) as i32,
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        super::BOREHEAD_BEARING
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `write` for a client packet: the breaking count and the wheels, in
    /// place of the origins.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_common(&mut nbt);
        nbt.put_int(
            "BlockBreakingAmount",
            self.visited
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len() as i32,
        );
        if self.initialized.load(Ordering::Relaxed) {
            nbt.put_int("ClientRockCutterAmount", self.wheels(0) as i32);
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `BoreheadBearingBlock.useItemOn`: a click on a running bearing winds it
/// down; the wrench turns it and places its contraption.
fn use_with_item(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if wrench::is_wrench(args.item_stack) {
        let result = wrench::use_on(args);
        if result == BlockActionResult::Success
            && let Some(bearing) = bearing_at(args.world, args.position)
            && bearing.running()
        {
            bearing.disassemble(args.world);
        }
        return result;
    }
    if !args.player.may_build() || args.player.get_entity().is_sneaking() {
        return BlockActionResult::Fail;
    }
    if !args.item_stack.is_empty() {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    let Some(bearing) = bearing_at(args.world, args.position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if bearing.running() {
        bearing.start_disassembly_slowdown(args.world);
    } else {
        bearing.assemble_next_tick.store(true, Ordering::Relaxed);
    }
    BlockActionResult::SuccessServer
}

/// `BoreheadBearingBlock`, a `DirectionalAxisKineticBlock`.
pub struct BoreheadBearingBlock;

impl BlockMetadata for BoreheadBearingBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("offroad", &[super::BOREHEAD_BEARING])
    }
}

impl BlockBehaviour for BoreheadBearingBlock {
    /// `DirectionalAxisKineticBlock.getStateForPlacement`, as Create's
    /// `DirectionalAxisKineticBlock` has it for a block like this one,
    /// whose axis comes from its `facing` and `axis_along_first`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        kinetics::relays::directional_axis_kinetic_on(&args, true)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_with_item(&args)
    }
}

/// `tickLevelEvent`: the mining of every bearing, once the block entities
/// have ticked.
pub(crate) fn tick_multi_mining(world: &Arc<World>) {
    if LOADED.load(Ordering::Relaxed) == 0 {
        return;
    }
    world
        .multi_mining
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .tick(world);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wheel_searches_a_box_the_size_of_its_radius_rounded_at_the_corners() {
        let centre = Vector3::new(10.5, 64.5, -2.5);
        // Under and beside the wheel, and a block's width out.
        assert!(in_search_box(10, 63, -3, &centre));
        assert!(in_search_box(11, 63, -2, &centre));
        assert!(in_search_box(10, 64, -2, &centre));
        assert!(in_search_box(9, 64, -2, &centre));
        // The corners round off by a block: a diagonal step is still in.
        assert!(in_search_box(9, 63, -4, &centre));
        // Two blocks out along an axis, or two diagonally, is beyond it.
        assert!(!in_search_box(12, 64, -2, &centre));
        assert!(!in_search_box(12, 62, -5, &centre));
    }

    #[test]
    fn a_mining_sync_names_its_blocks_with_their_progress() {
        let entries = [
            (BlockPos::new(1, 64, -2), 3),
            (BlockPos::new(5, 70, 1_000_003), -1),
        ];
        let data = sync_packet(-7, &entries);
        assert_eq!(&data[..4], &(-7i32).to_be_bytes());
        assert_eq!(&data[4..8], &2i32.to_be_bytes());
        assert_eq!(
            &data[8..16],
            &BlockPos::new(1, 64, -2).as_long().to_be_bytes()
        );
        assert_eq!(&data[16..18], &[0, 3]);
        assert_eq!(
            &data[18..26],
            &BlockPos::new(5, 70, 1_000_003).as_long().to_be_bytes()
        );
        // A block given up says invalid, and no progress.
        assert_eq!(&data[26..], &[1]);
    }
}
