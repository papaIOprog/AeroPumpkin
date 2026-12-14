//! Create's weighted ejector: winds up kinetically, holds a stack like a depot,
//! and launches items or entities along an exact ballistic arc to a target offset.
//!
//! Ported from `com.simibubi.create.content.logistics.depot`
//! (`EjectorBlock`, `EjectorBlockEntity`, `EjectorItem`, `EntityLauncher`,
//! `EjectorTriggerPacket`, `EjectorPlacementPacket`, `EjectorAwardPacket`,
//! `EjectorElytraPacket`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::inventory::{self, ItemHandler, can_stack};
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, NormalUseArgs, OnNeighborUpdateArgs,
    OnPlaceArgs, OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs,
    UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, direction_name, set_props};
use crate::mods::create::kinetics::belt::{self, TransportedItemStack};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::packets::{read_block_pos, write_block_pos};
use crate::net::ClientPlatform;
use crate::world::World;

/// `AllBlocks.WEIGHTED_EJECTOR` / `AllBlockEntityTypes.WEIGHTED_EJECTOR`.
pub const WEIGHTED_EJECTOR: &str = "create:weighted_ejector";
/// S2C `AllPackets.S_PLACE_EJECTOR`.
pub const S_PLACE_EJECTOR: &str = "create:s_place_ejector";
/// C2S `AllPackets.PLACE_EJECTOR`.
pub const PLACE_EJECTOR: &str = "create:place_ejector";
/// C2S `AllPackets.TRIGGER_EJECTOR`.
pub const TRIGGER_EJECTOR: &str = "create:trigger_ejector";
/// C2S `AllPackets.EJECTOR_AWARD`.
pub const EJECTOR_AWARD: &str = "create:ejector_award";
/// C2S `AllPackets.EJECTOR_ELYTRA`.
pub const EJECTOR_ELYTRA: &str = "create:ejector_elytra";

/// `CStress` impact for `create:weighted_ejector`.
pub const STRESS_IMPACT: f32 = 2.0;
/// `CKinetics.maxEjectorDistance` default (32 blocks).
const MAX_EJECTOR_DISTANCE: i32 = 32;

/// `EjectorBlockEntity.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EjectorState {
    Charged,
    Launching,
    #[default]
    Retracting,
}

impl EjectorState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Charged => "CHARGED",
            Self::Launching => "LAUNCHING",
            Self::Retracting => "RETRACTING",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "CHARGED" => Self::Charged,
            "LAUNCHING" => Self::Launching,
            _ => Self::Retracting,
        }
    }
}

/// `EntityLauncher`: ballistic trajectory from `(0, 0)` to `(h, v)`.
#[derive(Debug, Clone, Copy)]
pub(super) struct EntityLauncher {
    pub horizontal_distance: i32,
    pub vertical_distance: i32,
    pub y_motion: f64,
    pub x_motion: f64,
    pub total_flying_ticks: f64,
}

impl EntityLauncher {
    #[must_use]
    pub fn new(horizontal: i32, vertical: i32) -> Self {
        let h = f64::from(horizontal.max(1));
        let v = f64::from(vertical);
        let y_peak = (v + (h + 0.5) / 8.0).max(0.0) + if horizontal <= 1 { 1.0 } else { 4.0 };
        let y_motion = (2.0 * y_peak / 13.0).sqrt() + 0.015 * y_peak;
        let denom = 2.0 * 7.0f64.ln() - 2.0 * 5.0f64.ln() - 2.0f64.ln();
        let t_peak = (98.0 / (25.0 * y_motion + 98.0)).ln() / denom;
        let fall = (y_peak - y_motion).max(0.0);
        let total_flying_ticks = fall.sqrt() * 4.87 + 0.115 * fall + t_peak;
        let x_denom = -10.6033 * (-1.0 + 0.91f64.powf(total_flying_ticks));
        let x_motion = if x_denom.abs() > 1e-6 {
            (h + 0.5) / x_denom
        } else {
            0.0
        };
        Self {
            horizontal_distance: horizontal,
            vertical_distance: vertical,
            y_motion,
            x_motion,
            total_flying_ticks: total_flying_ticks.max(3.0),
        }
    }

    /// Velocity vector for launching along `facing`.
    #[must_use]
    pub fn velocity(self, facing: BlockDirection) -> Vector3<f64> {
        let dir = facing.to_offset().to_f64();
        Vector3::new(dir.x * self.x_motion, self.y_motion, dir.z * self.x_motion)
    }

    /// Item position along the arc at `t` ticks after launch, relative to ejector center.
    #[must_use]
    pub fn launched_item_offset(self, t: f64, facing: BlockDirection) -> Vector3<f64> {
        let frac = (t / self.total_flying_ticks).clamp(0.0, 1.0);
        let dir = facing.to_offset().to_f64();
        let horiz = f64::from(self.horizontal_distance.max(1)) * frac;
        let peak = (f64::from(self.vertical_distance)
            + (f64::from(self.horizontal_distance) + 0.5) / 8.0)
            .max(0.0)
            + if self.horizontal_distance <= 1 {
                1.0
            } else {
                4.0
            };
        let y = f64::from(self.vertical_distance) * frac + 4.0 * peak * frac * (1.0 - frac);
        Vector3::new(dir.x * horiz, y + 0.5, dir.z * horiz)
    }
}

struct LaunchedItem {
    ticks: i32,
    stack: ItemStack,
}

struct EjectorData {
    horizontal_distance: i32,
    vertical_distance: i32,
    powered: bool,
    state: EjectorState,
    lid_value: f32,
    lid_target: f32,
    launch_pending: bool,
    max_stack_size: i32,
    held: Option<TransportedItemStack>,
    output_buffer: Vec<ItemStack>,
    launched_items: Vec<LaunchedItem>,
}

impl Default for EjectorData {
    fn default() -> Self {
        Self {
            horizontal_distance: 2,
            vertical_distance: 0,
            powered: false,
            state: EjectorState::Retracting,
            lid_value: 0.0,
            lid_target: 0.0,
            launch_pending: false,
            max_stack_size: 0,
            held: None,
            output_buffer: Vec::new(),
            launched_items: Vec::new(),
        }
    }
}

/// Create's `EjectorBlockEntity` (`create:weighted_ejector`).
pub struct EjectorBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    data: Mutex<EjectorData>,
}

impl EjectorBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            data: Mutex::new(EjectorData::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let ejector = Self::new(position);
        *ejector
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut d = ejector
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.horizontal_distance = nbt
            .get_int("HorizontalDistance")
            .unwrap_or(2)
            .clamp(0, MAX_EJECTOR_DISTANCE);
        d.vertical_distance = nbt
            .get_int("VerticalDistance")
            .unwrap_or(0)
            .clamp(-MAX_EJECTOR_DISTANCE, MAX_EJECTOR_DISTANCE);
        d.powered = nbt.get_bool("Powered").unwrap_or(false);
        d.state = nbt
            .get_string("State")
            .map_or(EjectorState::Retracting, EjectorState::from_str);
        if let Some(lid) = nbt.get_compound("Lid") {
            d.lid_value = lid.get_float("Value").unwrap_or(0.0);
            d.lid_target = lid.get_float("Target").unwrap_or(0.0);
        }
        d.max_stack_size = nbt.get_int("ScrollValue").unwrap_or(0).clamp(0, 64);
        if let Some(held) = nbt.get_compound("HeldItem") {
            d.held = TransportedItemStack::from_nbt(held);
        }
        if let Some(out) = nbt.get_compound("OutputBuffer")
            && let Some(stacks) = inventory::read_stacks(out)
        {
            d.output_buffer = stacks.into_iter().filter(|s| !s.is_empty()).collect();
        }
        if let Some(list) = nbt.get_list("LaunchedItems") {
            for tag in list {
                if let Some(comp) = tag.extract_compound()
                    && let Some(item_nbt) = comp.get_compound("Value")
                    && let Some(stack) = ItemStack::read_item_stack(item_nbt)
                {
                    d.launched_items.push(LaunchedItem {
                        ticks: comp.get_int("First").unwrap_or(0),
                        stack,
                    });
                }
            }
        }
        drop(d);
        ejector
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn effective_speed(&self) -> f32 {
        self.lock_kinetic().effective_speed()
    }

    fn facing(&self, world: &World) -> BlockDirection {
        crate::mods::create::decoration::facing_of(world.get_block_state_id(&self.position))
            .unwrap_or(BlockDirection::North)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    /// `EjectorBlockEntity.setTarget(h, v)`.
    pub fn set_target(&self, world: &Arc<World>, h: i32, v: i32) {
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.horizontal_distance = h.clamp(1, MAX_EJECTOR_DISTANCE);
        d.vertical_distance = v.clamp(-MAX_EJECTOR_DISTANCE, MAX_EJECTOR_DISTANCE);
        drop(d);
        self.sync(world);
    }

    /// `EjectorBlockEntity.activate`: queues launch on next tick.
    pub fn activate(&self) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .launch_pending = true;
    }

    /// Whether this ejector can accept another direct-belt item right now.
    #[must_use]
    pub fn can_accept_item(&self) -> bool {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.state == EjectorState::Charged && d.held.is_none()
    }

    /// Direct belt / funnel / launcher insertion (`DepotBehaviour`).
    pub fn insert_direct(
        &self,
        world: &Arc<World>,
        stack: &ItemStack,
        simulate: bool,
    ) -> ItemStack {
        let rem = self.insert(0, stack, simulate);
        if !simulate && rem.item_count != stack.item_count {
            self.sync(world);
        }
        rem
    }

    fn target_pos(&self, world: &World, h: i32, v: i32) -> BlockPos {
        let facing = self.facing(world);
        let dir = facing.to_offset();
        BlockPos::new(
            self.position.0.x + dir.x * h.max(1),
            self.position.0.y + v,
            self.position.0.z + dir.z * h.max(1),
        )
    }

    fn comparator_level(&self) -> u8 {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ref held) = d.held else {
            return 0;
        };
        if held.stack.is_empty() {
            return 0;
        }
        let max = if d.max_stack_size > 0 {
            d.max_stack_size
                .min(i32::from(held.stack.get_max_stack_size()))
        } else {
            i32::from(held.stack.get_max_stack_size())
        };
        let frac = f32::from(held.stack.item_count) / (max.max(1) as f32);
        (1.0 + frac.clamp(0.0, 1.0) * 14.0).floor().clamp(0.0, 15.0) as u8
    }

    fn activate_deferred(&self, world: &Arc<World>) {
        let (h, v, to_launch) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if d.state != EjectorState::Charged {
                return;
            }
            let mut items = Vec::new();
            if let Some(held) = d.held.take()
                && !held.stack.is_empty()
            {
                items.push(held.stack);
            }
            items.extend(d.output_buffer.drain(..).filter(|s| !s.is_empty()));
            d.state = EjectorState::Launching;
            d.lid_target = 1.0;
            for stack in &items {
                d.launched_items.push(LaunchedItem {
                    ticks: 0,
                    stack: stack.clone(),
                });
            }
            (d.horizontal_distance, d.vertical_distance, items)
        };
        let _ = to_launch;

        // Launch non-player, non-item entities standing on the ejector plate.
        let facing = self.facing(world);
        let launcher = EntityLauncher::new(h, v);
        let vel = launcher.velocity(facing);
        let plate = BoundingBox::from_block(&self.position).expand(0.0, 0.5, 0.0);
        for entity in world.get_entities_at_box(&plate) {
            if entity.get_player().is_some()
                || entity.get_item_entity().is_some()
                || entity.get_entity().entity_type.resource_name == "create:package"
            {
                continue;
            }
            entity.get_entity().velocity.store(vel);
            entity
                .get_entity()
                .velocity_dirty
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }

        let at = self.position.to_centered_f64();
        world.play_sound_fine(
            Sound::BlockWoodenTrapdoorClose,
            SoundCategory::Blocks,
            &at,
            0.35,
            1.0,
        );
        world.play_sound_fine(
            Sound::BlockChestOpen,
            SoundCategory::Blocks,
            &at,
            0.125,
            1.4,
        );
        self.sync(world);
    }

    #[expect(clippy::too_many_lines)]
    fn tick_ejector(&self, world: &Arc<World>) {
        let speed = self.effective_speed().abs();
        let facing = self.facing(world);
        let (should_launch, arrived, state_changed) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut changed = false;

            // Advance held item toward center (0.5) just like DepotBehaviour.
            if let Some(ref mut held) = d.held {
                held.prev_belt_position = held.belt_position;
                if held.belt_position < 0.5 {
                    held.belt_position = (held.belt_position + 0.125).min(0.5);
                }
            }

            // Advance flying items along trajectory.
            let launcher = EntityLauncher::new(d.horizontal_distance, d.vertical_distance);
            let total_ticks = launcher.total_flying_ticks.ceil() as i32;
            let mut arrived = Vec::new();
            let mut idx = 0;
            while idx < d.launched_items.len() {
                d.launched_items[idx].ticks += 1;
                if d.launched_items[idx].ticks >= total_ticks {
                    arrived.push(d.launched_items.remove(idx).stack);
                    changed = true;
                } else {
                    idx += 1;
                }
            }

            let mut do_launch = false;
            if d.launch_pending {
                d.launch_pending = false;
                if d.state == EjectorState::Charged {
                    do_launch = true;
                }
            }

            match d.state {
                EjectorState::Launching => {
                    d.lid_value += (1.0 - d.lid_value) * 0.8;
                    if d.lid_value > 15.0 / 16.0 {
                        d.lid_value = 1.0;
                        d.lid_target = 0.0;
                        d.state = EjectorState::Retracting;
                        changed = true;
                    }
                }
                EjectorState::Retracting => {
                    if speed > 0.0 {
                        let dist = if d.horizontal_distance == 0 && d.vertical_distance == 0 {
                            1.0
                        } else {
                            let h = f64::from(d.horizontal_distance);
                            let v = f64::from(d.vertical_distance);
                            h.hypot(v) as f32
                        };
                        let wind_up = (speed / 256.0) / dist.max(1.0);
                        d.lid_value = (d.lid_value - wind_up).max(0.0);
                        if d.lid_value <= 0.0 {
                            d.lid_value = 0.0;
                            d.state = EjectorState::Charged;
                            changed = true;
                        }
                    }
                }
                EjectorState::Charged => {
                    if !do_launch
                        && !d.powered
                        && let Some(ref held) = d.held
                        && !held.stack.is_empty()
                        && held.belt_position >= 0.49
                    {
                        let threshold = if d.max_stack_size > 0 {
                            d.max_stack_size
                        } else {
                            1
                        };
                        if i32::from(held.stack.item_count) >= threshold {
                            do_launch = true;
                        }
                    }
                }
            }

            (
                do_launch,
                (d.horizontal_distance, d.vertical_distance, arrived),
                changed,
            )
        };

        let (h, v, arrived_items) = arrived;
        if !arrived_items.is_empty() {
            let target = self.target_pos(world, h, v);
            let launcher = EntityLauncher::new(h, v);
            let drop_vel = launcher.velocity(facing) * 0.5;
            for stack in arrived_items {
                let mut remainder = stack;
                if let Some(direct) = belt::direct_input_at(world, &target) {
                    remainder = belt::handle_insertion_stack(
                        &direct,
                        world,
                        &remainder,
                        BlockDirection::Up,
                        false,
                    );
                } else if let Some(handler) = inventory::handler_at(world, &target) {
                    remainder = inventory::insert_stacked(handler.as_ref(), &remainder, false);
                }
                if !remainder.is_empty() {
                    world.drop_stack_at(
                        Vector3::new(
                            f64::from(target.0.x) + 0.5,
                            f64::from(target.0.y) + 0.5,
                            f64::from(target.0.z) + 0.5,
                        ),
                        drop_vel,
                        remainder,
                    );
                }
            }
        }

        if should_launch {
            self.activate_deferred(world);
        } else if state_changed {
            self.sync(world);
        }
    }

    fn update_powered(&self, world: &Arc<World>) {
        let powered = block_receives_redstone_power(world, &self.position);
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.powered != powered {
            d.powered = powered;
            drop(d);
            self.sync(world);
        }
    }

    fn drop_all(&self, world: &Arc<World>) {
        let facing = self.facing(world);
        let (h, v, held, output, launched) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                d.horizontal_distance,
                d.vertical_distance,
                d.held.take(),
                std::mem::take(&mut d.output_buffer),
                std::mem::take(&mut d.launched_items),
            )
        };
        let at = self.position.to_centered_f64();
        if let Some(h) = held
            && !h.stack.is_empty()
        {
            world.drop_stack_at(at, Vector3::default(), h.stack);
        }
        for stack in output {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
        let launcher = EntityLauncher::new(h, v);
        for item in launched {
            if !item.stack.is_empty() {
                let off = launcher.launched_item_offset(f64::from(item.ticks), facing);
                world.drop_stack_at(at + off, Vector3::default(), item.stack);
            }
        }
    }
}

impl ItemHandler for EjectorBlockEntity {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        if slot != 0 {
            return ItemStack::EMPTY.clone();
        }
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
            .as_ref()
            .map_or_else(|| ItemStack::EMPTY.clone(), |h| h.stack.clone())
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if slot != 0 || stack.is_empty() {
            return stack.clone();
        }
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if d.state != EjectorState::Charged {
            return stack.clone();
        }
        let max_limit = if d.max_stack_size > 0 {
            (d.max_stack_size as u8).min(stack.get_max_stack_size())
        } else {
            stack.get_max_stack_size()
        };
        if let Some(ref mut held) = d.held {
            if !can_stack(&held.stack, stack) {
                return stack.clone();
            }
            let space = max_limit.saturating_sub(held.stack.item_count);
            let moved = space.min(stack.item_count);
            if !simulate && moved > 0 {
                held.stack.increment(moved);
            }
            let rem = stack.item_count - moved;
            return if rem == 0 {
                ItemStack::EMPTY.clone()
            } else {
                stack.copy_with_count(rem)
            };
        }
        let moved = max_limit.min(stack.item_count);
        if !simulate && moved > 0 {
            let mut t = TransportedItemStack::new(stack.copy_with_count(moved));
            t.belt_position = 0.5;
            t.prev_belt_position = 0.5;
            d.held = Some(t);
        }
        let rem = stack.item_count - moved;
        if rem == 0 {
            ItemStack::EMPTY.clone()
        } else {
            stack.copy_with_count(rem)
        }
    }

    fn extract(&self, slot: usize, amount: u8, simulate: bool) -> ItemStack {
        if slot != 0 || amount == 0 {
            return ItemStack::EMPTY.clone();
        }
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ref mut held) = d.held else {
            return ItemStack::EMPTY.clone();
        };
        let take = amount.min(held.stack.item_count);
        let out = held.stack.copy_with_count(take);
        if !simulate {
            held.stack.decrement(take);
            if held.stack.is_empty() {
                d.held = None;
            }
        }
        out
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        let max = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_stack_size;
        if max > 0 { max.min(64) as u8 } else { 64 }
    }

    fn is_item_valid(&self, slot: usize, _stack: &ItemStack) -> bool {
        slot == 0
    }
}

impl KineticEntity for EjectorBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for EjectorBlockEntity {
    fn resource_location(&self) -> &'static str {
        WEIGHTED_EJECTOR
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
        self.tick_ejector(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self.lock_kinetic();
        kinetics::write_nbt(&kinetic, nbt);
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_int("HorizontalDistance", d.horizontal_distance);
        nbt.put_int("VerticalDistance", d.vertical_distance);
        nbt.put_bool("Powered", d.powered);
        nbt.put_string("State", d.state.as_str().to_owned());
        let mut lid = NbtCompound::new();
        lid.put_float("Value", d.lid_value);
        lid.put_float("Target", d.lid_target);
        lid.put_float("Speed", 0.0);
        nbt.put_compound("Lid", lid);
        nbt.put_int("ScrollValue", d.max_stack_size);
        if let Some(ref held) = d.held {
            nbt.put_compound("HeldItem", held.nbt());
        }
        let mut out_nbt = NbtCompound::new();
        inventory::write_stacks(&d.output_buffer, &mut out_nbt);
        nbt.put_compound("OutputBuffer", out_nbt);
        let launched: Vec<NbtTag> = d
            .launched_items
            .iter()
            .map(|item| {
                let mut c = NbtCompound::new();
                c.put_int("First", item.ticks);
                let mut v = NbtCompound::new();
                item.stack.write_item_stack(&mut v);
                c.put_compound("Value", v);
                NbtTag::Compound(c)
            })
            .collect();
        nbt.put("LaunchedItems", NbtTag::List(launched));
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

/// Returns the `EjectorBlockEntity` at `pos`, if present.
#[must_use]
pub fn ejector_at(world: &World, pos: &BlockPos) -> Option<Arc<EjectorBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// C2S `EjectorPlacementPacket` (`create:place_ejector`).
pub fn handle_place_ejector(player: &Arc<Player>, data: &[u8]) {
    if data.len() < 16 || player.is_spectator() || !player.may_build() {
        return;
    }
    let Ok(h_bytes): Result<[u8; 4], _> = data[0..4].try_into() else {
        return;
    };
    let Ok(v_bytes): Result<[u8; 4], _> = data[4..8].try_into() else {
        return;
    };
    let h = i32::from_be_bytes(h_bytes);
    let v = i32::from_be_bytes(v_bytes);
    let Some(pos) = read_block_pos(data, 8) else {
        return;
    };
    let mut rest = &data[16..];
    let Ok(dir_id) = VarInt::decode(&mut rest) else {
        return;
    };
    let Some(facing) = crate::mods::create::contraption::direction_from_3d(dir_id.0) else {
        return;
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, 20.0)
    {
        return;
    }
    let Some(ejector) = ejector_at(&world, &pos) else {
        return;
    };
    if facing.is_horizontal() {
        let (block, state) = world.get_block_and_state(&pos);
        if block.name == WEIGHTED_EJECTOR {
            let next = set_props(block, state.id, &[("facing", direction_name(facing))]);
            world.set_block_state(&pos, next, BlockFlags::NOTIFY_ALL);
        }
    }
    ejector.set_target(&world, h, v);
}

/// C2S `EjectorTriggerPacket` (`create:trigger_ejector`).
pub fn handle_trigger_ejector(player: &Arc<Player>, data: &[u8]) {
    let Some(pos) = read_block_pos(data, 0) else {
        return;
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&pos.chunk_position())
        || !world.block_within_reach(player, &pos, 20.0)
    {
        return;
    }
    if let Some(ejector) = ejector_at(&world, &pos) {
        ejector.activate();
    }
}

/// C2S `EjectorAwardPacket` (`create:ejector_award`) — no-op (advancement only).
pub const fn handle_ejector_award(_player: &Arc<Player>, _data: &[u8]) {}

/// C2S `EjectorElytraPacket` (`create:ejector_elytra`): starts player elytra glide.
pub fn handle_ejector_elytra(player: &Arc<Player>, data: &[u8]) {
    let Some(pos) = read_block_pos(data, 0) else {
        return;
    };
    let world = player.world();
    if world.block_within_reach(player, &pos, 20.0) {
        player.get_entity().set_fall_flying(true);
    }
}

fn send_place_request(player: &Player, pos: BlockPos) {
    if let ClientPlatform::Java(client) = &*player.client
        && client.has_mod_channel(S_PLACE_EJECTOR)
    {
        let mut buf = Vec::with_capacity(8);
        if write_block_pos(&mut buf, pos).is_ok() {
            let packet = CCustomPayload::new(S_PLACE_EJECTOR, &buf);
            if let Ok(bytes) = client.serialize_packet(&packet) {
                client.try_enqueue_packet(bytes);
            }
        }
    }
}

/// Create's `EjectorBlock` (`create:weighted_ejector`).
pub struct WeightedEjectorBlock;

impl BlockMetadata for WeightedEjectorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[WEIGHTED_EJECTOR])
    }
}

impl BlockBehaviour for WeightedEjectorBlock {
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
            &[
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(EjectorBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
        if let Some(ejector) = ejector_at(args.world, args.position) {
            ejector.update_powered(args.world);
        }
    }

    fn player_placed(&self, args: crate::block::PlayerPlacedArgs<'_>) {
        send_place_request(args.player, *args.position);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(ejector) = ejector_at(args.world, args.position) {
            ejector.update_powered(args.world);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            if let Some(ejector) = ejector_at(args.world, args.position) {
                ejector.drop_all(args.world);
            }
            if let Some(be) = args.world.get_block_entity(args.position) {
                kinetics::removed(args.world, &be);
            }
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(ejector) = ejector_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let extracted = ejector.extract(0, 64, false);
        if !extracted.is_empty() {
            let mut give = extracted;
            if !args.player.inventory.insert_stack_anywhere(&mut give) && !give.is_empty() {
                args.world
                    .drop_stack_at(args.position.to_centered_f64(), Vector3::default(), give);
            }
            ejector.sync(args.world);
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(ejector) = ejector_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if !args.item_stack.is_empty() {
            let rem = ejector.insert(0, args.item_stack, false);
            if rem.item_count != args.item_stack.item_count {
                if args.player.gamemode.load() != GameMode::Creative {
                    *args.item_stack = rem;
                }
                ejector.sync(args.world);
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        let base = args.entity.get_entity();
        let world = base.world.load_full();
        let pos = base.block_pos.load();
        let Some(ejector) = ejector_at(&world, &pos) else {
            return;
        };
        if let Some(item_entity) = args.entity.get_item_entity() {
            let mut stack = item_entity
                .get_item_stack()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let rem = ejector.insert(0, &stack, false);
            if rem.item_count != stack.item_count {
                stack = rem;
                if stack.is_empty() {
                    base.remove();
                } else {
                    *item_entity
                        .get_item_stack()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = stack;
                }
                ejector.sync(&world);
            }
            return;
        }
        if !base.is_sneaking() {
            let d = ejector
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ready = !d.powered && d.state == EjectorState::Charged && d.horizontal_distance > 0;
            drop(d);
            if ready {
                ejector.activate();
            }
        }
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if let Some(ejector) = ejector_at(args.world, args.position) {
            ejector
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .max_stack_size = args.settings.value.clamp(0, 64);
            ejector.sync(args.world);
            feedback_sound(args.world, args.position);
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(ejector_at(args.world, args.position).map_or(0, |e| e.comparator_level()))
    }
}

/// `EjectorItem`: triggers `create:s_place_ejector` handled on `player_placed`.
pub struct WeightedEjectorItem;

impl ItemMetadata for WeightedEjectorItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[WEIGHTED_EJECTOR])
    }
}

impl ItemBehaviour for WeightedEjectorItem {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_launcher_computes_positive_arc_and_flight_time() {
        let l = EntityLauncher::new(8, 2);
        assert!(l.y_motion > 0.5);
        assert!(l.x_motion > 0.1);
        assert!(l.total_flying_ticks >= 10.0);
        let end = l.launched_item_offset(l.total_flying_ticks, BlockDirection::East);
        assert!((end.x - 8.0).abs() < 0.01);
        assert!((end.y - 2.5).abs() < 0.01);
    }
}
