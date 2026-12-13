//! Create's mechanical arm (`create:mechanical_arm`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.mechanicalArm`.

use std::any::Any;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::Nbt;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::deserializer::NbtReadHelperJava;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CBlockUpdate, CCustomPayload};
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::belt::{self, read_block_pos, write_block_pos};
use super::crusher;
use super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    PathComputationType, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, is_replaceable, set_props};
use crate::mods::create::logistics::chute;
use crate::mods::create::logistics::funnel;
use crate::mods::create::logistics::inventory::{self, ItemHandler};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::is_item;
use crate::mods::packets::read_block_pos as read_wire_block_pos;
use crate::net::ClientPlatform;
use crate::world::World;

pub const MECHANICAL_ARM: &str = "create:mechanical_arm";

/// Create's `AllPackets.PLACE_ARM` (C2S): interaction points selected by the
/// client when placing an arm.
pub const PLACE_ARM: &str = "create:place_arm";
/// Create's `AllPackets.S_PLACE_ARM` (S2C): tells the placing client to flush
/// its selected interaction points back to the server.
pub const S_PLACE_ARM: &str = "create:s_place_arm";

/// `CStress.setImpact(2.0)` on `AllBlocks.MECHANICAL_ARM`.
const STRESS_IMPACT: f32 = 2.0;
/// `CLogistics.mechanicalArmRange` default (5 blocks).
const ARM_RANGE: i32 = 5;
/// `SmartBlockEntity.lazyTickRate` default (10 ticks).
const LAZY_TICK_RATE: i32 = 10;
/// Maximum interaction points accepted in one `create:place_arm` packet.
const MAX_INTERACTION_POINTS: usize = 128;

/// `ArmBlockEntity.Phase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    SearchInputs,
    MoveToInput,
    SearchOutputs,
    MoveToOutput,
    Dancing,
}

impl Phase {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SearchInputs => "SEARCH_INPUTS",
            Self::MoveToInput => "MOVE_TO_INPUT",
            Self::SearchOutputs => "SEARCH_OUTPUTS",
            Self::MoveToOutput => "MOVE_TO_OUTPUT",
            Self::Dancing => "DANCING",
        }
    }

    fn from_str(name: &str) -> Self {
        match name {
            "MOVE_TO_INPUT" => Self::MoveToInput,
            "SEARCH_OUTPUTS" => Self::SearchOutputs,
            "MOVE_TO_OUTPUT" => Self::MoveToOutput,
            "DANCING" => Self::Dancing,
            _ => Self::SearchInputs,
        }
    }
}

/// `ArmBlockEntity.SelectionMode` (`ScrollValue` 0..=2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionMode {
    RoundRobin = 0,
    ForcedRoundRobin = 1,
    PreferFirst = 2,
}

impl SelectionMode {
    const fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::ForcedRoundRobin,
            2 => Self::PreferFirst,
            _ => Self::RoundRobin,
        }
    }
}

/// `ArmInteractionPoint.Mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointMode {
    Deposit,
    Take,
}

impl PointMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Deposit => "DEPOSIT",
            Self::Take => "TAKE",
        }
    }

    fn from_str(name: &str) -> Self {
        if name == "TAKE" {
            Self::Take
        } else {
            Self::Deposit
        }
    }
}

/// Known `AllArmInteractionPointTypes` identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointKind {
    Depot,
    Belt,
    Chute,
    Funnel,
    CrushingWheels,
    Saw,
    Basin,
    BlazeBurner,
    Crafter,
    Deployer,
    Millstone,
    Packager,
    Campfire,
    Composter,
    Jukebox,
    RespawnAnchor,
}

impl PointKind {
    const fn id(self) -> &'static str {
        match self {
            Self::Depot => "create:depot",
            Self::Belt => "create:belt",
            Self::Chute => "create:chute",
            Self::Funnel => "create:funnel",
            Self::CrushingWheels => "create:crushing_wheels",
            Self::Saw => "create:saw",
            Self::Basin => "create:basin",
            Self::BlazeBurner => "create:blaze_burner",
            Self::Crafter => "create:crafter",
            Self::Deployer => "create:deployer",
            Self::Millstone => "create:millstone",
            Self::Packager => "create:packager",
            Self::Campfire => "create:campfire",
            Self::Composter => "create:composter",
            Self::Jukebox => "create:jukebox",
            Self::RespawnAnchor => "create:respawn_anchor",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "create:depot" => Some(Self::Depot),
            "create:belt" => Some(Self::Belt),
            "create:chute" => Some(Self::Chute),
            "create:funnel" => Some(Self::Funnel),
            "create:crushing_wheels" => Some(Self::CrushingWheels),
            "create:saw" => Some(Self::Saw),
            "create:basin" => Some(Self::Basin),
            "create:blaze_burner" => Some(Self::BlazeBurner),
            "create:crafter" => Some(Self::Crafter),
            "create:deployer" => Some(Self::Deployer),
            "create:millstone" => Some(Self::Millstone),
            "create:packager" => Some(Self::Packager),
            "create:campfire" => Some(Self::Campfire),
            "create:composter" => Some(Self::Composter),
            "create:jukebox" => Some(Self::Jukebox),
            "create:respawn_anchor" => Some(Self::RespawnAnchor),
            _ => None,
        }
    }

    const fn is_deposit_only(self) -> bool {
        matches!(
            self,
            Self::Funnel
                | Self::CrushingWheels
                | Self::BlazeBurner
                | Self::Campfire
                | Self::RespawnAnchor
        )
    }

    /// `ArmInteractionPointType.canCreatePoint`.
    fn matches_block(self, world: &World, pos: &BlockPos, state: BlockStateId) -> bool {
        let name = Block::from_state_id(state).name;
        match self {
            Self::Depot => matches!(
                name,
                "create:depot" | "create:weighted_ejector" | "create:track_station"
            ),
            Self::Belt => {
                name == "create:belt"
                    && belt::can_transport(state)
                    && !matches!(
                        world.get_block(&pos.up()).name,
                        "create:andesite_tunnel" | "create:brass_tunnel"
                    )
            }
            Self::Chute => chute::is_chute(state),
            Self::Funnel => {
                funnel::is_funnel(state)
                    && mods::state_prop(state, "extracting") != Some("true")
                    && funnel::belt_funnel_shape(state) != Some("pushing")
            }
            Self::CrushingWheels => name == "create:crushing_wheel_controller",
            Self::Saw => {
                name == "create:mechanical_saw"
                    && mods::state_prop(state, "facing") == Some("up")
                    && world
                        .get_block_entity(pos)
                        .and_then(|be| kinetics::speed(&be))
                        .is_some_and(|speed| speed != 0.0)
            }
            Self::Basin => name == "create:basin",
            Self::BlazeBurner => name == "create:blaze_burner",
            Self::Crafter => name == "create:mechanical_crafter",
            Self::Deployer => name == "create:deployer",
            Self::Millstone => name == "create:millstone",
            Self::Packager => matches!(name, "create:packager" | "create:repackager"),
            Self::Campfire => matches!(name, "campfire" | "soul_campfire"),
            Self::Composter => name == "composter",
            Self::Jukebox => name == "jukebox",
            Self::RespawnAnchor => name == "respawn_anchor",
        }
    }
}

/// `ArmInteractionPoint.isInteractable`: whether right-clicking `pos` with a
/// mechanical arm selects it instead of placing the arm.
#[must_use]
pub fn is_interactable(world: &World, pos: &BlockPos, state: BlockStateId) -> bool {
    const ALL: [PointKind; 16] = [
        PointKind::Basin,
        PointKind::Belt,
        PointKind::BlazeBurner,
        PointKind::Chute,
        PointKind::Crafter,
        PointKind::CrushingWheels,
        PointKind::Deployer,
        PointKind::Depot,
        PointKind::Funnel,
        PointKind::Millstone,
        PointKind::Packager,
        PointKind::Saw,
        PointKind::Campfire,
        PointKind::Composter,
        PointKind::Jukebox,
        PointKind::RespawnAnchor,
    ];
    ALL.iter().any(|kind| kind.matches_block(world, pos, state))
}

#[derive(Clone)]
struct InteractionPoint {
    kind: PointKind,
    pos: BlockPos,
    mode: PointMode,
}

impl InteractionPoint {
    fn serialize(&self, anchor: BlockPos) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_string("Type", self.kind.id().to_owned());
        let relative = BlockPos::new(
            self.pos.0.x - anchor.0.x,
            self.pos.0.y - anchor.0.y,
            self.pos.0.z - anchor.0.z,
        );
        write_block_pos(relative, "Pos", &mut nbt);
        nbt.put_string("Mode", self.mode.as_str().to_owned());
        nbt
    }

    fn deserialize(nbt: &NbtCompound, world: &World, anchor: BlockPos) -> Option<Self> {
        let kind = PointKind::from_id(nbt.get_string("Type")?)?;
        let rel = read_block_pos(nbt, "Pos")?;
        let pos = BlockPos::new(
            anchor.0.x + rel.0.x,
            anchor.0.y + rel.0.y,
            anchor.0.z + rel.0.z,
        );
        let state = world.get_block_state_id(&pos);
        if !kind.matches_block(world, &pos, state) {
            return None;
        }
        let mode = if kind.is_deposit_only() {
            PointMode::Deposit
        } else {
            nbt.get_string("Mode")
                .map_or(PointMode::Deposit, PointMode::from_str)
        };
        Some(Self { kind, pos, mode })
    }

    fn is_valid(&self, world: &World) -> bool {
        self.kind
            .matches_block(world, &self.pos, world.get_block_state_id(&self.pos))
    }

    fn keep_alive(&self, world: &World) {
        if self.kind == PointKind::Belt {
            belt::lock_item_at_segment(world, &self.pos);
        }
    }

    fn slot_count(&self, world: &Arc<World>) -> usize {
        if self.kind.is_deposit_only() {
            return 0;
        }
        inventory::handler_at(world, &self.pos).map_or(0, |handler| handler.slots())
    }

    fn extract(&self, world: &Arc<World>, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if self.kind.is_deposit_only() {
            return ItemStack::EMPTY.clone();
        }
        let Some(handler) = inventory::handler_at(world, &self.pos) else {
            return ItemStack::EMPTY.clone();
        };
        handler.extract(slot, amount, simulate)
    }

    fn insert(&self, world: &Arc<World>, stack: &ItemStack, simulate: bool) -> ItemStack {
        match self.kind {
            PointKind::Funnel => {
                let state = world.get_block_state_id(&self.pos);
                if mods::state_prop(state, "powered") == Some("true") {
                    return stack.clone();
                }
                funnel::try_insert(world, &self.pos, stack, simulate)
            }
            PointKind::CrushingWheels => {
                if let Some(entity) = crusher::controller_at(world, &self.pos)
                    && let Some(controller) = crusher::as_controller(&entity)
                {
                    return controller.insert_stack(world, stack, simulate);
                }
                stack.clone()
            }
            PointKind::BlazeBurner => {
                super::machines::burner::try_insert_from_arm(world, &self.pos, stack, simulate)
            }
            _ => {
                let Some(handler) = inventory::handler_at(world, &self.pos) else {
                    return stack.clone();
                };
                insert_first_slot(handler.as_ref(), stack, simulate)
            }
        }
    }
}

/// `ItemHandlerHelper.insertItem`: tries slots in order until the stack is
/// placed or no slot takes any more.
fn insert_first_slot(handler: &dyn ItemHandler, stack: &ItemStack, simulate: bool) -> ItemStack {
    if stack.is_empty() {
        return ItemStack::EMPTY.clone();
    }
    let mut remaining = stack.clone();
    for slot in 0..handler.slots() {
        remaining = handler.insert(slot, &remaining, simulate);
        if remaining.is_empty() {
            break;
        }
    }
    remaining
}

struct ArmState {
    inputs: Vec<InteractionPoint>,
    outputs: Vec<InteractionPoint>,
    pending_points: Option<Vec<NbtCompound>>,
    update_points: bool,
    phase: Phase,
    chased_index: i32,
    chased_progress: f32,
    held_item: ItemStack,
    selection_mode: SelectionMode,
    last_input_index: i32,
    last_output_index: i32,
    redstone_locked: bool,
    goggles: bool,
}

impl Default for ArmState {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            outputs: Vec::new(),
            pending_points: None,
            update_points: true,
            phase: Phase::SearchInputs,
            chased_index: -1,
            chased_progress: 0.0,
            held_item: ItemStack::EMPTY.clone(),
            selection_mode: SelectionMode::RoundRobin,
            last_input_index: -1,
            last_output_index: -1,
            redstone_locked: false,
            goggles: false,
        }
    }
}

/// Create's `ArmBlockEntity`.
pub struct ArmBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<ArmState>,
    lazy_counter: AtomicI32,
    changed: AtomicBool,
}

impl ArmBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            state: Mutex::new(ArmState::default()),
            lazy_counter: AtomicI32::new(0),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let arm = Self::new(position);
        *arm.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut state = arm
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.held_item = nbt
            .get_compound("HeldItem")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::EMPTY.clone());
        state.phase = nbt
            .get_string("Phase")
            .map_or(Phase::SearchInputs, Phase::from_str);
        state.chased_index = nbt.get_int("TargetPointIndex").unwrap_or(0);
        state.chased_progress = nbt.get_float("MovementProgress").unwrap_or(0.0);
        state.redstone_locked = nbt.get_bool("Powered").unwrap_or(false);
        state.goggles = nbt.get_bool("Goggles").unwrap_or(false);
        state.selection_mode = SelectionMode::from_i32(nbt.get_int("ScrollValue").unwrap_or(0));
        if let Some(list) = nbt.get_list("InteractionPoints") {
            let compounds: Vec<NbtCompound> = list
                .iter()
                .take(MAX_INTERACTION_POINTS)
                .filter_map(|tag| match tag {
                    NbtTag::Compound(c) => Some(c.clone()),
                    _ => None,
                })
                .collect();
            state.pending_points = Some(compounds);
            state.update_points = true;
        }
        drop(state);
        arm
    }

    fn speed(&self) -> f32 {
        let data = self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if data.over_stressed { 0.0 } else { data.speed }
    }

    fn set_pending_points(&self, points: Vec<NbtCompound>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pending_points = Some(points);
        state.update_points = true;
        drop(state);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `Level.isAreaLoaded(pos, range + 1)`: wait until every chunk within the
    /// arm's reach is loaded before resolving `InteractionPoints`, or targets
    /// across chunk borders read as air and get wiped.
    fn area_loaded(&self, world: &World) -> bool {
        let radius = ARM_RANGE + 1;
        let min_cx = (self.position.0.x - radius) >> 4;
        let max_cx = (self.position.0.x + radius) >> 4;
        let min_cz = (self.position.0.z - radius) >> 4;
        let max_cz = (self.position.0.z + radius) >> 4;
        for cx in min_cx..=max_cx {
            for cz in min_cz..=max_cz {
                if !world
                    .level
                    .is_chunk_loaded(&pumpkin_util::math::vector2::Vector2::new(cx, cz))
                {
                    return false;
                }
            }
        }
        true
    }

    fn init_interaction_points(&self, world: &Arc<World>) {
        let pending = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.update_points {
                return;
            }
            state.pending_points.clone()
        };
        let Some(pending) = pending else {
            return;
        };
        if !self.area_loaded(world) {
            return;
        }
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        for tag in &pending {
            let Some(point) = InteractionPoint::deserialize(tag, world, self.position) else {
                continue;
            };
            match point.mode {
                PointMode::Deposit => outputs.push(point),
                PointMode::Take => inputs.push(point),
            }
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.inputs = inputs;
        state.outputs = outputs;
        state.update_points = false;
        drop(state);
        self.sync(world);
    }

    fn sync(&self, world: &Arc<World>) {
        self.changed.store(false, Ordering::Relaxed);
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `ArmBlockEntity.redstoneUpdate`.
    fn redstone_update(&self, world: &Arc<World>) {
        let powered = block_receives_redstone_power(world, &self.position);
        let unlocked = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.redstone_locked == powered {
                return;
            }
            state.redstone_locked = powered;
            !powered
        };
        self.sync(world);
        if unlocked {
            self.search_for_item(world);
        }
    }

    fn simulate_insertion(
        world: &Arc<World>,
        outputs: &[InteractionPoint],
        stack: &ItemStack,
    ) -> ItemStack {
        let mut rest = stack.clone();
        for point in outputs {
            if point.is_valid(world) {
                rest = point.insert(world, &rest, true);
            }
            if rest.is_empty() {
                break;
            }
        }
        rest
    }

    fn distributable_amount(
        world: &Arc<World>,
        outputs: &[InteractionPoint],
        input: &InteractionPoint,
        slot: usize,
    ) -> u8 {
        let stack = input.extract(world, slot, 64, true);
        if stack.is_empty() {
            return 0;
        }
        let remainder = Self::simulate_insertion(world, outputs, &stack);
        if !remainder.is_empty() && remainder.item.id == stack.item.id {
            stack.item_count.saturating_sub(remainder.item_count)
        } else {
            stack.item_count
        }
    }

    /// `ArmBlockEntity.searchForItem`.
    fn search_for_item(&self, world: &Arc<World>) {
        let (inputs, outputs, mode, last_input, locked) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.inputs.clone(),
                state.outputs.clone(),
                state.selection_mode,
                state.last_input_index,
                state.redstone_locked,
            )
        };
        if locked || inputs.is_empty() {
            return;
        }

        let start = if mode == SelectionMode::PreferFirst {
            0
        } else {
            (last_input + 1).max(0) as usize
        };
        let end = if mode == SelectionMode::ForcedRoundRobin {
            ((last_input + 2).max(0) as usize).min(inputs.len())
        } else {
            inputs.len()
        };

        let mut found = None;
        'scan: for (idx, point) in inputs.iter().enumerate().take(end).skip(start) {
            if !point.is_valid(world) {
                continue;
            }
            for slot in 0..point.slot_count(world) {
                if Self::distributable_amount(world, &outputs, point, slot) > 0 {
                    found = Some(idx as i32);
                    break 'scan;
                }
            }
        }

        if let Some(index) = found {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.phase = Phase::MoveToInput;
            state.chased_index = index;
            state.chased_progress = 0.0;
            state.last_input_index = index;
            if state.last_input_index >= state.inputs.len() as i32 - 1 {
                state.last_input_index = -1;
            }
            drop(state);
            self.sync(world);
            return;
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if mode == SelectionMode::RoundRobin
            || state.last_input_index >= state.inputs.len() as i32 - 1
        {
            state.last_input_index = -1;
        }
    }

    /// `ArmBlockEntity.searchForDestination`.
    fn search_for_destination(&self, world: &Arc<World>) {
        let (outputs, held, mode, last_output) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.outputs.clone(),
                state.held_item.clone(),
                state.selection_mode,
                state.last_output_index,
            )
        };
        if held.is_empty() || outputs.is_empty() {
            return;
        }

        let start = if mode == SelectionMode::PreferFirst {
            0
        } else {
            (last_output + 1).max(0) as usize
        };
        let end = if mode == SelectionMode::ForcedRoundRobin {
            ((last_output + 2).max(0) as usize).min(outputs.len())
        } else {
            outputs.len()
        };

        let mut found = None;
        for (idx, point) in outputs.iter().enumerate().take(end).skip(start) {
            if !point.is_valid(world) {
                continue;
            }
            let remainder = point.insert(world, &held, true);
            if remainder.are_equal(&held) && remainder.item_count == held.item_count {
                continue;
            }
            found = Some(idx as i32);
            break;
        }

        if let Some(index) = found {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.phase = Phase::MoveToOutput;
            state.chased_index = index;
            state.chased_progress = 0.0;
            state.last_output_index = index;
            if state.last_output_index >= state.outputs.len() as i32 - 1 {
                state.last_output_index = -1;
            }
            drop(state);
            self.sync(world);
            return;
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if mode == SelectionMode::RoundRobin
            || state.last_output_index >= state.outputs.len() as i32 - 1
        {
            state.last_output_index = -1;
        }
    }

    /// `ArmBlockEntity.collectItem`.
    fn collect_item(&self, world: &Arc<World>) {
        let (target, outputs, prev_held) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let target = usize::try_from(state.chased_index)
                .ok()
                .and_then(|idx| state.inputs.get(idx).cloned());
            (target, state.outputs.clone(), state.held_item.clone())
        };

        if let Some(point) = target
            && point.is_valid(world)
        {
            for slot in 0..point.slot_count(world) {
                let amount = Self::distributable_amount(world, &outputs, &point, slot);
                if amount == 0 {
                    continue;
                }
                let taken = point.extract(world, slot, amount, false);
                let changed_kind =
                    taken.item.id != prev_held.item.id || taken.is_empty() != prev_held.is_empty();
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.held_item = taken;
                state.phase = Phase::SearchOutputs;
                state.chased_progress = 0.0;
                state.chased_index = -1;
                drop(state);
                self.sync(world);
                if changed_kind {
                    world.play_sound_fine(
                        Sound::EntityItemPickup,
                        SoundCategory::Blocks,
                        &self.position.to_centered_f64(),
                        0.125,
                        0.5 + rand::random::<f32>() * 0.25,
                    );
                }
                return;
            }
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.phase = Phase::SearchInputs;
        state.chased_progress = 0.0;
        state.chased_index = -1;
        drop(state);
        self.sync(world);
    }

    /// `ArmBlockEntity.depositItem`.
    fn deposit_item(&self, world: &Arc<World>) {
        let (target, held) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let target = usize::try_from(state.chased_index)
                .ok()
                .and_then(|idx| state.outputs.get(idx).cloned());
            (target, state.held_item.clone())
        };

        let remainder = if let Some(point) = target
            && point.is_valid(world)
        {
            point.insert(world, &held, false)
        } else {
            held
        };

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.phase = if remainder.is_empty() {
            Phase::SearchInputs
        } else {
            Phase::SearchOutputs
        };
        state.held_item = remainder;
        state.chased_progress = 0.0;
        state.chased_index = -1;
        drop(state);
        self.sync(world);
    }

    fn check_for_music(&self, world: &Arc<World>) {
        let (has_music, currently_dancing) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let music = state.inputs.iter().chain(&state.outputs).any(|point| {
                point.kind == PointKind::Jukebox
                    && mods::state_prop(world.get_block_state_id(&point.pos), "has_record")
                        == Some("true")
            });
            (music, state.phase == Phase::Dancing)
        };
        if has_music != currently_dancing {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .phase = if has_music {
                Phase::Dancing
            } else {
                Phase::SearchInputs
            };
            self.sync(world);
        }
    }

    fn lazy_tick(&self, world: &Arc<World>) {
        let (progress, phase) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.chased_progress, state.phase)
        };
        if progress < 0.5 {
            return;
        }
        match phase {
            Phase::SearchInputs | Phase::Dancing => self.check_for_music(world),
            Phase::SearchOutputs => self.search_for_destination(world),
            Phase::MoveToInput | Phase::MoveToOutput => {}
        }
    }
}

impl KineticEntity for ArmBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for ArmBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            false,
        ) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
        self.init_interaction_points(world);

        let speed = self.speed().abs();
        let (target_reached, progress, phase, keep_alive_point) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_reached = state.chased_progress >= 1.0;
            state.chased_progress = (state.chased_progress + speed.min(256.0) / 1024.0).min(1.0);
            let reached = !was_reached && state.chased_progress >= 1.0;
            let keep = if state.chased_progress < 1.0 && state.phase == Phase::MoveToInput {
                usize::try_from(state.chased_index)
                    .ok()
                    .and_then(|idx| state.inputs.get(idx).cloned())
            } else {
                None
            };
            (reached, state.chased_progress, state.phase, keep)
        };

        let lazy_now = {
            let next = self.lazy_counter.fetch_add(1, Ordering::Relaxed) + 1;
            if next >= LAZY_TICK_RATE {
                self.lazy_counter.store(0, Ordering::Relaxed);
                true
            } else {
                false
            }
        };

        if progress < 1.0 {
            if let Some(point) = keep_alive_point {
                point.keep_alive(world);
            }
            if lazy_now {
                self.lazy_tick(world);
            }
            return;
        }

        match phase {
            Phase::MoveToInput => self.collect_item(world),
            Phase::MoveToOutput => self.deposit_item(world),
            Phase::SearchInputs | Phase::Dancing => self.search_for_item(world),
            Phase::SearchOutputs => {}
        }

        if target_reached || lazy_now {
            self.lazy_tick(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);

        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("ScrollValue", state.selection_mode as i32);
        let points: Vec<NbtTag> = if state.update_points
            && let Some(pending) = &state.pending_points
        {
            pending.iter().cloned().map(NbtTag::Compound).collect()
        } else {
            state
                .inputs
                .iter()
                .chain(&state.outputs)
                .map(|point| NbtTag::Compound(point.serialize(self.position)))
                .collect()
        };
        nbt.put_list("InteractionPoints", points);
        nbt.put_string("Phase", state.phase.as_str().to_owned());
        nbt.put_bool("Powered", state.redstone_locked);
        nbt.put_bool("Goggles", state.goggles);
        let mut held_nbt = NbtCompound::new();
        if !state.held_item.is_empty() {
            state.held_item.write_item_stack(&mut held_nbt);
        }
        nbt.put_compound("HeldItem", held_nbt);
        nbt.put_int("TargetPointIndex", state.chased_index);
        nbt.put_float("MovementProgress", state.chased_progress);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        MECHANICAL_ARM
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = Arc::clone(&self) as Arc<dyn BlockEntity>;
        kinetics::removed(world, &entity);
        let held = std::mem::replace(
            &mut self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .held_item,
            ItemStack::EMPTY.clone(),
        );
        if !held.is_empty() {
            world.drop_stack_at(position.to_centered_f64(), Vector3::default(), held);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The mechanical arm block entity at `position`.
#[must_use]
pub fn arm_at(world: &World, position: &BlockPos) -> Option<Arc<ArmBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// Decodes `ArmPlacementPacket` (`create:place_arm`):
/// `CatnipStreamCodecs.COMPOUND_LIST_TAG` (`VarInt(len)` + `len` unnamed
/// compounds) followed by `BlockPos.STREAM_CODEC` (8-byte packed long).
#[must_use]
pub fn decode_place_arm(data: &[u8]) -> Option<(Vec<NbtCompound>, BlockPos)> {
    let mut rest = data;
    let raw_len = VarInt::decode(&mut rest).ok()?.0;
    let len = usize::try_from(raw_len).ok()?;
    if len > MAX_INTERACTION_POINTS {
        return None;
    }
    let mut cursor = Cursor::new(rest);
    let mut compounds = Vec::with_capacity(len);
    for _ in 0..len {
        let mut helper = NbtReadHelperJava::new(&mut cursor);
        let nbt = Nbt::read_unnamed(&mut helper).ok()?;
        compounds.push(nbt.root_tag);
    }
    let consumed = usize::try_from(cursor.position()).ok()?;
    let tail = rest.get(consumed..)?;
    let pos = read_wire_block_pos(tail, 0)?;
    Some((compounds, pos))
}

/// `ArmPlacementPacket.handle`: receives the client's selected interaction
/// points for a newly placed mechanical arm.
pub fn handle_place_arm(player: &Arc<Player>, data: &[u8]) {
    let Some((points, pos)) = decode_place_arm(data) else {
        return;
    };
    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, 20.0)
    {
        return;
    }
    let Some(arm) = arm_at(&world, &pos) else {
        return;
    };
    // Filter out points past `ARM_RANGE` as a server-side bound too.
    let filtered: Vec<NbtCompound> = points
        .into_iter()
        .filter(|tag| {
            read_block_pos(tag, "Pos").is_some_and(|rel| {
                let dist_sq = i64::from(rel.0.x).pow(2)
                    + i64::from(rel.0.y).pow(2)
                    + i64::from(rel.0.z).pow(2);
                dist_sq <= i64::from(ARM_RANGE) * i64::from(ARM_RANGE)
            })
        })
        .collect();
    arm.set_pending_points(filtered);
}

fn send_place_arm_request(player: &Player, pos: BlockPos) {
    let body = pos.as_long().to_be_bytes();
    let packet = CCustomPayload::new(S_PLACE_ARM, &body);
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(S_PLACE_ARM)
        && let Ok(bytes) = client.serialize_packet(&packet)
    {
        client.try_enqueue_packet(bytes);
    }
}

/// Create's `ArmItem`: prevents placing an arm when clicking an interactable
/// block, and sends `create:s_place_arm` after placing so the client flushes
/// its selected targets.
pub struct ArmItem;

impl ItemMetadata for ArmItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[MECHANICAL_ARM])
    }
}

impl ItemBehaviour for ArmItem {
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
        if !player.may_build() {
            return BlockActionResult::Fail;
        }
        let world = player.world();
        let clicked_state = world.get_block_state_id(&location);
        if is_interactable(&world, &location, clicked_state) {
            return BlockActionResult::Success;
        }
        let target_pos = if is_replaceable(&world, &location) {
            location
        } else {
            location.offset(face.to_offset())
        };
        if !world.is_in_build_limit(target_pos)
            || world.is_in_spawn_protection(player, &target_pos)
            || !is_replaceable(&world, &target_pos)
        {
            return BlockActionResult::Fail;
        }
        let Some(arm_block) = Block::from_item_id(item.item.id) else {
            return BlockActionResult::Pass;
        };
        let state_id = set_props(
            arm_block,
            arm_block.default_state.id,
            &[("ceiling", bool_str(face == BlockDirection::Down))],
        );
        for shape in BlockState::from_id(state_id).get_block_collision_shapes_at(&target_pos) {
            if !world
                .get_entities_at_box(&shape.at_pos(target_pos))
                .is_empty()
            {
                return BlockActionResult::Fail;
            }
        }
        world.set_block_state(&target_pos, state_id, BlockFlags::NOTIFY_ALL);
        player.try_send_client_packet(&CBlockUpdate::new(
            target_pos,
            VarInt(i32::from(state_id.as_u16())),
        ));
        world.play_sound_fine(
            Sound::BlockMetalPlace,
            SoundCategory::Blocks,
            &target_pos.to_centered_f64(),
            1.0,
            0.8,
        );
        if player.gamemode.load() != GameMode::Creative {
            item.decrement(1);
        }
        send_place_arm_request(player, target_pos);
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn take_held_item(
    world: &Arc<World>,
    position: &BlockPos,
    player: &Arc<Player>,
) -> BlockActionResult {
    let Some(arm) = arm_at(world, position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let held = {
        let mut state = arm
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.held_item.is_empty() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        state.phase = Phase::SearchInputs;
        std::mem::replace(&mut state.held_item, ItemStack::EMPTY.clone())
    };
    offer_or_drop_stack(player.as_ref(), held);
    arm.sync(world);
    BlockActionResult::Success
}

/// Create's `ArmBlock`.
pub struct ArmBlock;

impl BlockMetadata for ArmBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[MECHANICAL_ARM])
    }
}

impl BlockBehaviour for ArmBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        // `args.direction` is `clicked_face.opposite()`, so `Up` means ceiling.
        set_props(
            args.block,
            args.block.default_state.id,
            &[("ceiling", bool_str(args.direction == BlockDirection::Up))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
        if let Some(arm) = arm_at(args.world, args.position) {
            arm.redstone_update(args.world);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(arm) = arm_at(args.world, args.position) {
            arm.redstone_update(args.world);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        take_held_item(args.world, args.position, args.player)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if is_item(args.item_stack, "create:goggles")
            && let Some(arm) = arm_at(args.world, args.position)
        {
            let equipped = {
                let mut state = arm
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.goggles {
                    false
                } else {
                    state.goggles = true;
                    true
                }
            };
            if equipped {
                arm.sync(args.world);
                return BlockActionResult::Success;
            }
        }
        take_held_item(args.world, args.position, args.player)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(arm) = arm_at(args.world, args.position) else {
            return;
        };
        let next = SelectionMode::from_i32(args.settings.value.clamp(0, 2));
        let changed = {
            let mut state = arm
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.selection_mode == next {
                false
            } else {
                state.selection_mode = next;
                true
            }
        };
        if changed {
            feedback_sound(args.world, args.position);
            arm.sync(args.world);
        }
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_nbt::serializer::{NbtWriteHelper, NbtWriteHelperJava};
    use pumpkin_protocol::ser::NetworkWriteExt;

    use super::*;

    #[test]
    fn place_arm_packet_decodes_compound_list_and_position() {
        let mut p1 = NbtCompound::new();
        p1.put_string("Type", "create:depot".to_owned());
        write_block_pos(BlockPos::new(1, 0, -2), "Pos", &mut p1);
        p1.put_string("Mode", "TAKE".to_owned());

        let mut p2 = NbtCompound::new();
        p2.put_string("Type", "create:funnel".to_owned());
        write_block_pos(BlockPos::new(-1, 1, 0), "Pos", &mut p2);
        p2.put_string("Mode", "DEPOSIT".to_owned());

        let pos = BlockPos::new(-50, 142, -300);
        let mut bytes = Vec::new();
        bytes.write_var_int(&VarInt(2)).unwrap();
        for tag in [p1, p2] {
            let mut writer = NbtWriteHelperJava::new(&mut bytes);
            writer.write_u8(10).unwrap(); // TAG_Compound (unnamed network root)
            tag.serialize_content(&mut writer).unwrap();
        }
        bytes.extend_from_slice(&pos.as_long().to_be_bytes());

        let (decoded, decoded_pos) = decode_place_arm(&bytes).expect("valid packet");
        assert_eq!(decoded_pos, pos);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].get_string("Type"), Some("create:depot"));
        assert_eq!(decoded[0].get_string("Mode"), Some("TAKE"));
        assert_eq!(
            read_block_pos(&decoded[0], "Pos"),
            Some(BlockPos::new(1, 0, -2))
        );
        assert_eq!(decoded[1].get_string("Type"), Some("create:funnel"));
        assert_eq!(decoded[1].get_string("Mode"), Some("DEPOSIT"));

        // Over-limit list is refused before reading.
        let mut huge = Vec::new();
        huge.write_var_int(&VarInt(MAX_INTERACTION_POINTS as i32 + 1))
            .unwrap();
        assert!(decode_place_arm(&huge).is_none());
    }
}
