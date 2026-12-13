//! Create's encased fan (`create:encased_fan`), nozzle (`create:nozzle`),
//! `AirCurrent` and `FanProcessing`, ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.fan`.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component::DataComponent;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::EntityType;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::HeatLevel;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, FacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::recipe::{DynamicRecipe, OwnedCookingRecipe, OwnedCookingRecipeType};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::super::belt::{self, TransportedItemStack};
use super::super::processing::{apply_recipe_on, multiplied_output};
use super::super::{self as kinetics, KineticCell, KineticData, KineticEntity, TransportedResult};
use super::burner;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    PathComputationType, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::mods::create::logistics::{chute, depot, inventory};
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::{ExplosionInteraction, World};

pub const ENCASED_FAN: &str = "create:encased_fan";
pub const NOZZLE: &str = "create:nozzle";

/// `CStress.setImpact(2.0)` on `AllBlocks.ENCASED_FAN`.
const STRESS_IMPACT: f32 = 2.0;
/// `CKinetics` defaults for encased fans.
const FAN_PUSH_DISTANCE: f32 = 20.0;
const FAN_PULL_DISTANCE: f32 = 20.0;
const FAN_ROTATION_ARGMAX: f32 = 256.0;
const FAN_BLOCK_CHECK_RATE: i32 = 30;
const FAN_PROCESSING_TIME: i32 = 150;
/// Ticks between entity scans in `EncasedFanBlockEntity` and `NozzleBlockEntity`.
const ENTITY_SCAN_RATE: i32 = 5;
/// `AirCurrent.DEPTH_TEST_COORDINATES`: five sample points across a block face.
const DEPTH_TEST_COORDINATES: [(f64, f64); 5] = [
    (0.25, 0.25),
    (0.25, 0.75),
    (0.5, 0.5),
    (0.75, 0.25),
    (0.75, 0.75),
];

/// `AllFanProcessingTypes`, ordered by `FanProcessingTypeRegistry` priority
/// (highest first: splashing 400, haunting 300, smoking 200, blasting 100).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanProcessingType {
    Splashing,
    Haunting,
    Smoking,
    Blasting,
}

impl FanProcessingType {
    const BY_PRIORITY: [Self; 4] = [
        Self::Splashing,
        Self::Haunting,
        Self::Smoking,
        Self::Blasting,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::Splashing => "create:splashing",
            Self::Haunting => "create:haunting",
            Self::Smoking => "create:smoking",
            Self::Blasting => "create:blasting",
        }
    }

    fn matches_name(self, name: &str) -> bool {
        name == self.id()
            || matches!(
                (self, name),
                (Self::Splashing, "SPLASHING")
                    | (Self::Haunting, "HAUNTING")
                    | (Self::Smoking, "SMOKING")
                    | (Self::Blasting, "BLASTING")
            )
    }

    /// `FanProcessingType.getAt`: the highest-priority catalyst at `position`.
    #[must_use]
    pub fn at(world: &World, position: &BlockPos) -> Option<Self> {
        Self::BY_PRIORITY
            .into_iter()
            .find(|kind| kind.is_valid_at(world, position))
    }

    fn is_valid_at(self, world: &World, position: &BlockPos) -> bool {
        let (fluid, fluid_state) = world.get_fluid_and_fluid_state(position);
        let (block, state) = world.get_block_and_state(position);
        match self {
            Self::Splashing => {
                (!fluid_state.is_empty
                    && (fluid.id == Fluid::WATER.id || fluid.id == Fluid::FLOWING_WATER.id))
                    || mods::block_has_tag(block, "create:fan_processing_catalysts/splashing")
            }
            Self::Haunting => {
                if !mods::block_has_tag(block, "create:fan_processing_catalysts/haunting") {
                    return false;
                }
                if is_unlit_campfire(block, state.id) {
                    return false;
                }
                mods::state_prop(state.id, "flame_type").is_none_or(|flame| flame == "soul")
            }
            Self::Smoking => {
                if !mods::block_has_tag(block, "create:fan_processing_catalysts/smoking") {
                    return false;
                }
                if is_unlit_campfire(block, state.id) {
                    return false;
                }
                if mods::state_prop(state.id, "flame_type").is_some_and(|flame| flame != "regular")
                {
                    return false;
                }
                burner::heat_level(state.id).is_none_or(|heat| heat == HeatLevel::Smouldering)
            }
            Self::Blasting => {
                if !fluid_state.is_empty
                    && (fluid.id == Fluid::LAVA.id || fluid.id == Fluid::FLOWING_LAVA.id)
                {
                    return true;
                }
                mods::block_has_tag(block, "create:fan_processing_catalysts/blasting")
                    && burner::heat_level(state.id)
                        .is_none_or(|heat| heat.is_at_least(HeatLevel::Fading))
            }
        }
    }

    /// `canProcess`.
    fn can_process(self, world: &World, stack: &ItemStack) -> bool {
        if stack.is_empty() {
            return false;
        }
        match self {
            Self::Splashing => {
                pumpkin_data::mods::processing_recipe("create:splashing", stack.item).is_some()
            }
            Self::Haunting => {
                pumpkin_data::mods::processing_recipe("create:haunting", stack.item).is_some()
            }
            Self::Smoking => cooking_result(world, stack.item, CookingKind::Smoking).is_some(),
            Self::Blasting => {
                cooking_result(world, stack.item, CookingKind::Smelting).is_some()
                    || cooking_result(world, stack.item, CookingKind::Blasting).is_some()
                    || !stack.has_data_component(DataComponent::FireResistant)
            }
        }
    }

    /// `process`: `None` means leave the stack untouched; `Some(vec![])` burns
    /// it up (blasting non-smeltable or food items).
    fn process(self, world: &World, stack: &ItemStack) -> Option<Vec<ItemStack>> {
        if stack.is_empty() {
            return None;
        }
        match self {
            Self::Splashing => {
                let recipe = pumpkin_data::mods::processing_recipe("create:splashing", stack.item)?;
                Some(apply_recipe_on(stack, recipe))
            }
            Self::Haunting => {
                let recipe = pumpkin_data::mods::processing_recipe("create:haunting", stack.item)?;
                Some(apply_recipe_on(stack, recipe))
            }
            Self::Smoking => {
                let out = cooking_result(world, stack.item, CookingKind::Smoking)?;
                Some(multiplied_output(stack, &out))
            }
            Self::Blasting => {
                let smoking = cooking_result(world, stack.item, CookingKind::Smoking);
                let smelting = cooking_result(world, stack.item, CookingKind::Smelting)
                    .or_else(|| cooking_result(world, stack.item, CookingKind::Blasting));
                if let Some(out) = smelting
                    && smoking
                        .as_ref()
                        .is_none_or(|smoked| smoked.item.id != out.item.id)
                {
                    return Some(multiplied_output(stack, &out));
                }
                Some(Vec::new())
            }
        }
    }

    /// `affectEntity`: fire, lava, blindness/slowness or water effects on
    /// living entities caught in the stream.
    fn affect_entity(self, world: &Arc<World>, entity: &Arc<dyn EntityBase>) {
        let base = entity.get_entity();
        match self {
            Self::Blasting => {
                if !base.is_fire_immune() {
                    entity.set_on_fire_for(10.0);
                    entity.damage(entity.as_ref(), 4.0, DamageType::LAVA);
                }
            }
            Self::Smoking => {
                if !base.is_fire_immune() {
                    entity.set_on_fire_for(2.0);
                    entity.damage(entity.as_ref(), 2.0, DamageType::IN_FIRE);
                }
            }
            Self::Haunting => {
                if let Some(living) = entity.get_living_entity() {
                    living.add_effect(Effect {
                        effect_type: &StatusEffect::BLINDNESS,
                        duration: 30,
                        amplifier: 0,
                        ambient: false,
                        show_particles: false,
                        show_icon: true,
                        blend: false,
                    });
                    living.add_effect(Effect {
                        effect_type: &StatusEffect::SLOWNESS,
                        duration: 20,
                        amplifier: 1,
                        ambient: false,
                        show_particles: false,
                        show_icon: true,
                        blend: false,
                    });
                }
            }
            Self::Splashing => {
                if matches!(
                    base.entity_type.id,
                    id if id == EntityType::ENDERMAN.id
                        || id == EntityType::SNOW_GOLEM.id
                        || id == EntityType::BLAZE.id
                ) {
                    entity.damage(entity.as_ref(), 2.0, DamageType::DROWN);
                }
                if base.is_on_fire() {
                    base.extinguish();
                    let pitch = 1.6 + (rand::random::<f32>() - rand::random::<f32>()) * 0.4;
                    world.play_sound_fine(
                        Sound::EntityGenericExtinguishFire,
                        SoundCategory::Neutral,
                        &base.pos.load(),
                        0.7,
                        pitch,
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum CookingKind {
    Smelting,
    Blasting,
    Smoking,
}

fn cooking_result(world: &World, item: &Item, kind: CookingKind) -> Option<ItemStack> {
    let server = world.server.upgrade()?;
    server.recipe_manager.with_recipes(|recipes| {
        recipes.iter().find_map(|recipe| {
            let DynamicRecipe::Cooking(cooking) = recipe else {
                return None;
            };
            let entry: &OwnedCookingRecipe = match (kind, cooking) {
                (CookingKind::Smelting, OwnedCookingRecipeType::Smelting(r))
                | (CookingKind::Blasting, OwnedCookingRecipeType::Blasting(r))
                | (CookingKind::Smoking, OwnedCookingRecipeType::Smoking(r)) => r,
                _ => return None,
            };
            if entry.recipe_id.ends_with("_manual_only") || !entry.ingredient.match_item(item) {
                return None;
            }
            let out_item = Item::from_registry_key(&entry.result.item_id)?;
            Some(ItemStack::new(entry.result.count, out_item))
        })
    })
}

fn is_unlit_campfire(block: &Block, state_id: BlockStateId) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_CAMPFIRES)
        && block.properties(state_id).is_some_and(|props| {
            props
                .to_props()
                .iter()
                .any(|(key, value)| *key == "lit" && *value == "false")
        })
}

/// `FanProcessing.applyProcessing(TransportedItemStack, ...)`.
fn apply_transported(
    transported: &mut TransportedItemStack,
    world: &World,
    kind: FanProcessingType,
) -> TransportedResult {
    if !transported
        .processed_by()
        .is_some_and(|existing| kind.matches_name(existing))
    {
        transported.set_processed_by(Some(kind.id().to_owned()));
        let time = if kind.can_process(world, &transported.stack) {
            processing_time_for_count(transported.stack.item_count)
        } else {
            -1
        };
        transported.set_processing_time(time);
        return TransportedResult::DoNothing;
    }
    let remaining = transported.processing_time();
    if remaining == -1 {
        return TransportedResult::DoNothing;
    }
    transported.set_processing_time(remaining - 1);
    if remaining > 0 {
        return TransportedResult::DoNothing;
    }
    let Some(stacks) = kind.process(world, &transported.stack) else {
        return TransportedResult::DoNothing;
    };
    let outputs: Vec<TransportedItemStack> = stacks
        .into_iter()
        .map(|stack| {
            let mut copy = transported.similar(stack);
            copy.locked = false;
            copy.clear_fan_processing();
            copy
        })
        .collect();
    if outputs.is_empty() {
        TransportedResult::Remove
    } else {
        TransportedResult::Convert {
            outputs,
            held: None,
        }
    }
}

const fn processing_time_for_count(count: u8) -> i32 {
    let modifier = (count.saturating_sub(1) / 16) as i32 + 1;
    FAN_PROCESSING_TIME * modifier + 1
}

/// One span of an `AirCurrent` carrying a single `FanProcessingType` (or none).
#[derive(Clone, Copy)]
struct Segment {
    end_offset: i32,
    kind: Option<FanProcessingType>,
}

/// A belt segment or depot caught in an `AirCurrent`.
#[derive(Clone, Copy)]
struct AffectedHandler {
    pos: BlockPos,
    kind: FanProcessingType,
}

/// `AirCurrent`: the stream of air blown or pulled in front of a fan.
struct AirCurrent {
    direction: BlockDirection,
    pushing: bool,
    max_distance: f32,
    segments: Vec<Segment>,
    bounds: BoundingBox,
    handlers: Vec<AffectedHandler>,
    caught_ids: Vec<i32>,
    /// Per-`ItemEntity` processing progress `(type, ticks_remaining)`.
    item_progress: HashMap<i32, (FanProcessingType, i32)>,
}

impl Default for AirCurrent {
    fn default() -> Self {
        Self {
            direction: BlockDirection::North,
            pushing: true,
            max_distance: 0.0,
            segments: Vec::new(),
            bounds: BoundingBox::new(Vector3::default(), Vector3::default()),
            handlers: Vec::new(),
            caught_ids: Vec::new(),
            item_progress: HashMap::new(),
        }
    }
}

impl AirCurrent {
    fn limit(&self) -> i32 {
        let floored = self.max_distance as i32;
        if (floored as f32 - self.max_distance).abs() < f32::EPSILON {
            floored
        } else {
            floored + 1
        }
    }

    /// `AirCurrent.getTypeAt`.
    fn type_at(&self, offset: f32) -> Option<FanProcessingType> {
        if offset < 0.0 || offset > self.max_distance {
            return None;
        }
        for segment in &self.segments {
            let hit = if self.pushing {
                offset <= segment.end_offset as f32
            } else {
                offset >= segment.end_offset as f32
            };
            if hit {
                return segment.kind;
            }
        }
        None
    }

    /// `AirCurrent.rebuild`.
    fn rebuild(&mut self, world: &World, start: BlockPos, facing_dir: BlockDirection, speed: f32) {
        if speed == 0.0 {
            self.max_distance = 0.0;
            self.segments.clear();
            self.handlers.clear();
            self.caught_ids.clear();
            self.item_progress.clear();
            self.bounds = BoundingBox::new(Vector3::default(), Vector3::default());
            return;
        }
        self.direction = facing_dir;
        self.pushing = air_flow_direction(speed, facing_dir) == Some(facing_dir);
        let max = max_distance_for(speed);
        self.max_distance = flow_limit(world, start, max, facing_dir);

        self.segments.clear();
        let limit = self.limit();
        let (search_start, search_end, step, to_offset) = if self.pushing {
            (1, limit, 1, -1)
        } else {
            (limit, 1, -1, 0)
        };
        let mut current: Option<Option<FanProcessingType>> = None;
        let mut active: Option<FanProcessingType> = None;
        let mut i = search_start;
        while i * step <= search_end * step {
            let pos = start.offset(facing_dir.to_offset() * i);
            if let Some(found) = FanProcessingType::at(world, &pos) {
                active = Some(found);
            }
            match current {
                None => current = Some(active),
                Some(prev) if prev != active => {
                    self.segments.push(Segment {
                        end_offset: i + to_offset,
                        kind: prev,
                    });
                    current = Some(active);
                }
                _ => {}
            }
            i += step;
        }
        if let Some(prev) = current {
            self.segments.push(Segment {
                end_offset: search_end + step + to_offset,
                kind: prev,
            });
        }

        if self.max_distance < 0.25 {
            self.bounds = BoundingBox::new(Vector3::default(), Vector3::default());
        } else {
            let first = start.offset(facing_dir.to_offset());
            let mut min = first.0.to_f64();
            let mut max_pt = min.add_raw(1.0, 1.0, 1.0);
            let dir = facing_dir.to_offset();
            let factor = f64::from(self.max_distance - 1.0);
            let sx = f64::from(dir.x) * factor;
            let sy = f64::from(dir.y) * factor;
            let sz = f64::from(dir.z) * factor;
            if factor > 0.0 {
                if sx < 0.0 {
                    min.x += sx;
                } else {
                    max_pt.x += sx;
                }
                if sy < 0.0 {
                    min.y += sy;
                } else {
                    max_pt.y += sy;
                }
                if sz < 0.0 {
                    min.z += sz;
                } else {
                    max_pt.z += sz;
                }
            } else {
                // `AABB.contract(scale).move(scale)` when `maxDistance` is in [0.25, 1.0).
                if sx < 0.0 {
                    min.x -= sx;
                } else {
                    max_pt.x -= sx;
                }
                if sy < 0.0 {
                    min.y -= sy;
                } else {
                    max_pt.y -= sy;
                }
                if sz < 0.0 {
                    min.z -= sz;
                } else {
                    max_pt.z -= sz;
                }
                min = min.add_raw(sx, sy, sz);
                max_pt = max_pt.add_raw(sx, sy, sz);
            }
            self.bounds = BoundingBox::new(min, max_pt);
        }

        self.find_handlers(world, start);
    }

    /// `AirCurrent.findAffectedHandlers`.
    fn find_handlers(&mut self, world: &World, start: BlockPos) {
        self.handlers.clear();
        let limit = self.limit();
        for i in 1..=limit {
            let segment_type = self.type_at((i - 1) as f32);
            for y_off in [0, 1] {
                let pos = start
                    .offset(self.direction.to_offset() * i)
                    .down_height(y_off);
                let has_handler =
                    belt::belt_at(world, &pos).is_some() || depot::depot_at(world, &pos).is_some();
                if has_handler
                    && let Some(kind) = FanProcessingType::at(world, &pos).or(segment_type)
                {
                    self.handlers.push(AffectedHandler { pos, kind });
                }
                if self.direction.to_axis() == Axis::Y {
                    break;
                }
            }
        }
    }

    /// `AirCurrent.findEntities`.
    fn find_entities(&mut self, world: &World) {
        self.caught_ids.clear();
        if self.max_distance < 0.25 {
            self.item_progress.clear();
            return;
        }
        for entity in world.get_entities_at_box(&self.bounds) {
            self.caught_ids.push(entity.get_entity().entity_id);
        }
        self.item_progress
            .retain(|id, _| self.caught_ids.contains(id));
    }

    /// `AirCurrent.tickAffectedEntities`.
    fn tick_entities(&mut self, world: &Arc<World>, start: BlockPos, speed: f32) {
        if self.max_distance <= 0.0 {
            return;
        }
        let flow = if self.pushing {
            self.direction.to_offset()
        } else {
            self.direction.opposite().to_offset()
        };
        let speed_abs = speed.abs();
        let center = start.to_centered_f64();
        let bounds = self.bounds;
        let direction = self.direction;
        let max_distance = f64::from(self.max_distance);

        let ids = std::mem::take(&mut self.caught_ids);
        let mut kept = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(entity) = world.get_entity_by_id(id) else {
                self.item_progress.remove(&id);
                continue;
            };
            let base = entity.get_entity();
            if base.is_removed()
                || !base.bounding_box.load().intersects(&bounds)
                || is_player_creative_flying(&entity)
            {
                self.item_progress.remove(&id);
                continue;
            }
            kept.push(id);
            let pos = base.pos.load();
            let sneak_mod = if base.is_sneaking() { 4096.0 } else { 512.0 };
            let dist_old = pos.sub(&center).length().max(1.0e-4);
            let accel = f64::from(speed_abs) / sneak_mod / (dist_old / max_distance);
            let prev = base.velocity.load();
            let x_in = (f64::from(flow.x) * accel - prev.x).clamp(-5.0, 5.0);
            let y_in = (f64::from(flow.y) * accel - prev.y).clamp(-5.0, 5.0);
            let z_in = (f64::from(flow.z) * accel - prev.z).clamp(-5.0, 5.0);
            base.velocity
                .store(prev.add_raw(x_in / 8.0, y_in / 8.0, z_in / 8.0));
            base.velocity_dirty.store(true, Ordering::Relaxed);
            if let Some(living) = entity.get_living_entity() {
                living.fall_distance.store(0.0);
            }

            let dist = aligned_distance_to_face(pos, start, direction);
            let Some(kind) = self.type_at(dist as f32) else {
                continue;
            };
            if let Some(item) = entity.get_item_entity() {
                self.tick_item_entity(world, id, item, kind);
            } else {
                kind.affect_entity(world, &entity);
            }
        }
        self.caught_ids = kept;
    }

    fn tick_item_entity(
        &mut self,
        world: &Arc<World>,
        id: i32,
        item: &ItemEntity,
        kind: FanProcessingType,
    ) {
        let stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if stack.is_empty() {
            return;
        }
        let entry = self.item_progress.entry(id).or_insert_with(|| {
            let ticks = if kind.can_process(world, &stack) {
                processing_time_for_count(stack.item_count)
            } else {
                -1
            };
            (kind, ticks)
        });
        if entry.0 != kind {
            let ticks = if kind.can_process(world, &stack) {
                processing_time_for_count(stack.item_count)
            } else {
                -1
            };
            *entry = (kind, ticks);
        }
        if entry.1 < 0 {
            return;
        }
        entry.1 -= 1;
        if entry.1 != 0 {
            return;
        }
        let Some(mut outputs) = kind.process(world, &stack) else {
            return;
        };
        self.item_progress.remove(&id);
        if outputs.is_empty() {
            item.get_entity().remove();
            return;
        }
        let first = outputs.remove(0);
        *item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = first;
        let pos = item.get_entity().pos.load();
        let vel = item.get_entity().velocity.load();
        for extra in outputs {
            world.drop_stack_at(pos, vel, extra);
        }
    }

    /// `AirCurrent.tickAffectedHandlers`.
    fn tick_handlers(&self, world: &Arc<World>) {
        for target in &self.handlers {
            if let Some(entity) = belt::belt_at(world, &target.pos)
                && let Some(belt_be) = belt::as_belt(&entity)
            {
                belt_be.process_segment(world, 0.51, |stack| {
                    apply_transported(stack, world, target.kind)
                });
            } else if let Some(depot_be) = depot::depot_at(world, &target.pos) {
                depot_be.process_held(world, 0.51, |stack| {
                    apply_transported(stack, world, target.kind)
                });
            }
        }
    }
}

/// `IAirCurrentSource.getMaxDistance`.
#[must_use]
pub(in crate::mods::create) fn max_distance_for(speed: f32) -> f32 {
    let factor = (speed.abs() / FAN_ROTATION_ARGMAX).min(1.0);
    let end = if speed > 0.0 {
        FAN_PUSH_DISTANCE
    } else {
        FAN_PULL_DISTANCE
    };
    3.0 + factor * (end - 3.0)
}

/// `KineticBlockEntity.convertToDirection`.
const fn convert_to_direction(speed: f32, direction: BlockDirection) -> f32 {
    match direction {
        BlockDirection::East | BlockDirection::Up | BlockDirection::South => speed,
        BlockDirection::West | BlockDirection::Down | BlockDirection::North => -speed,
    }
}

/// `EncasedFanBlockEntity.getAirFlowDirection`.
#[must_use]
pub(in crate::mods::create) fn air_flow_direction(
    speed: f32,
    facing_dir: BlockDirection,
) -> Option<BlockDirection> {
    if speed == 0.0 {
        return None;
    }
    if convert_to_direction(speed, facing_dir) > 0.0 {
        Some(facing_dir)
    } else {
        Some(facing_dir.opposite())
    }
}

/// `VecHelper.alignedDistanceToFace`.
fn aligned_distance_to_face(pos: Vector3<f64>, block_pos: BlockPos, face: BlockDirection) -> f64 {
    let (coord, block_coord, positive) = match face {
        BlockDirection::East => (pos.x, f64::from(block_pos.0.x), true),
        BlockDirection::West => (pos.x, f64::from(block_pos.0.x), false),
        BlockDirection::Up => (pos.y, f64::from(block_pos.0.y), true),
        BlockDirection::Down => (pos.y, f64::from(block_pos.0.y), false),
        BlockDirection::South => (pos.z, f64::from(block_pos.0.z), true),
        BlockDirection::North => (pos.z, f64::from(block_pos.0.z), false),
    };
    (coord - (block_coord + if positive { 1.0 } else { 0.0 })).abs()
}

/// `AirCurrent.isPlayerCreativeFlying`.
fn is_player_creative_flying(entity: &Arc<dyn EntityBase>) -> bool {
    entity.get_player().is_some_and(|player| {
        player.is_creative()
            && player
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .flying
    })
}

/// `AirCurrent.getFlowLimit`: how far air travels from `start` along
/// `facing_dir`, up to `max`, stopped by solid collision boxes except
/// `create:fan_transparent` blocks.
#[must_use]
pub fn flow_limit(world: &World, start: BlockPos, max: f32, facing_dir: BlockDirection) -> f32 {
    let steps = max.ceil() as i32;
    for i in 0..steps {
        let pos = start.offset(facing_dir.to_offset() * (i + 1));
        if !world.level.is_chunk_loaded(&pos.chunk_position()) {
            return i as f32;
        }
        let (block, state) = world.get_block_and_state(&pos);
        if mods::block_has_tag(block, "create:fan_transparent") {
            continue;
        }
        let shapes: Vec<BoundingBox> = state.get_block_collision_shapes().collect();
        if shapes.is_empty() {
            continue;
        }
        if state.is_full_cube() {
            return i as f32;
        }
        let depth = find_max_depth(&shapes, facing_dir);
        if depth.is_infinite() {
            continue;
        }
        return ((f64::from(i) + depth + 1.0 / 32.0) as f32).min(max);
    }
    max
}

/// `AirCurrent.findMaxDepth`: penetration depth along `direction` across the
/// five sample points; `f64::INFINITY` when any sample point passes through.
fn find_max_depth(shapes: &[BoundingBox], direction: BlockDirection) -> f64 {
    let axis = direction.to_axis();
    let positive = matches!(
        direction,
        BlockDirection::East | BlockDirection::Up | BlockDirection::South
    );
    let mut max_depth = 0.0f64;
    for &(u, v) in &DEPTH_TEST_COORDINATES {
        let depth = if positive {
            let mut min = f64::INFINITY;
            for bb in shapes {
                if box_covers_uv(bb, axis, u, v) {
                    min = min.min(coord_min(bb, axis));
                }
            }
            if min.is_infinite() {
                return f64::INFINITY;
            }
            min
        } else {
            let mut max = f64::NEG_INFINITY;
            for bb in shapes {
                if box_covers_uv(bb, axis, u, v) {
                    max = max.max(coord_max(bb, axis));
                }
            }
            if max.is_infinite() {
                return f64::INFINITY;
            }
            1.0 - max
        };
        max_depth = max_depth.max(depth);
    }
    max_depth
}

fn box_covers_uv(bb: &BoundingBox, axis: Axis, u: f64, v: f64) -> bool {
    match axis {
        Axis::X => bb.min.y <= u && u <= bb.max.y && bb.min.z <= v && v <= bb.max.z,
        Axis::Y => bb.min.x <= u && u <= bb.max.x && bb.min.z <= v && v <= bb.max.z,
        Axis::Z => bb.min.x <= u && u <= bb.max.x && bb.min.y <= v && v <= bb.max.y,
    }
}

const fn coord_min(bb: &BoundingBox, axis: Axis) -> f64 {
    match axis {
        Axis::X => bb.min.x,
        Axis::Y => bb.min.y,
        Axis::Z => bb.min.z,
    }
}

const fn coord_max(bb: &BoundingBox, axis: Axis) -> f64 {
    match axis {
        Axis::X => bb.max.x,
        Axis::Y => bb.max.y,
        Axis::Z => bb.max.z,
    }
}

// ---------------------------------------------------------------------------
// Encased Fan
// ---------------------------------------------------------------------------

/// Create's `EncasedFanBlockEntity`.
pub struct EncasedFanBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    current: Mutex<AirCurrent>,
    update_cooldown: AtomicI32,
    entity_cooldown: AtomicI32,
    update_airflow: AtomicBool,
}

impl EncasedFanBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            current: Mutex::new(AirCurrent::default()),
            update_cooldown: AtomicI32::new(0),
            entity_cooldown: AtomicI32::new(0),
            update_airflow: AtomicBool::new(true),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let fan = Self::new(position);
        *fan.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        fan
    }

    #[must_use]
    pub fn speed(&self) -> f32 {
        kinetics::cell_speed(&self.kinetic)
    }

    /// `getAirflowOriginSide`: the direction the fan faces.
    #[must_use]
    pub fn origin_side(&self, world: &World) -> BlockDirection {
        facing(world.get_block_state_id(&self.position)).unwrap_or(BlockDirection::North)
    }

    /// `blockInFrontChanged`.
    pub fn block_in_front_changed(&self) {
        self.update_airflow.store(true, Ordering::Relaxed);
    }

    /// `updateChute`: notifies a chute directly above or below a vertical fan.
    pub fn update_chute(&self, world: &Arc<World>) {
        let dir = self.origin_side(world);
        if dir.to_axis() != Axis::Y {
            return;
        }
        let target = self.position.offset(dir.to_offset());
        let Some(chute_be) = chute::chute_at(world, &target) else {
            return;
        };
        if dir == BlockDirection::Down {
            chute_be.update_pull(world);
        } else {
            chute_be.update_push(world, 1);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl KineticEntity for EncasedFanBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }

    fn speed_changed(&self, world: &Arc<World>, _previous: f32) {
        self.update_airflow.store(true, Ordering::Relaxed);
        self.update_chute(world);
    }
}

impl BlockEntity for EncasedFanBlockEntity {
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
        let cooldown = self.update_cooldown.fetch_sub(1, Ordering::Relaxed);
        if cooldown <= 0 {
            self.update_cooldown
                .store(FAN_BLOCK_CHECK_RATE, Ordering::Relaxed);
            self.update_airflow.store(true, Ordering::Relaxed);
        }
        let speed = self.speed();
        let origin = self.origin_side(world);
        if self.update_airflow.swap(false, Ordering::Relaxed) {
            self.current
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .rebuild(world, self.position, origin, speed);
            self.sync(world);
        }
        if speed == 0.0 {
            return;
        }
        let scan = self.entity_cooldown.fetch_sub(1, Ordering::Relaxed) <= 0;
        if scan {
            self.entity_cooldown
                .store(ENTITY_SCAN_RATE, Ordering::Relaxed);
        }
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if scan {
            current.find_entities(world);
        }
        current.tick_entities(world, self.position, speed);
        current.tick_handlers(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ENCASED_FAN
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = Arc::clone(&self) as Arc<dyn BlockEntity>;
        kinetics::removed(world, &entity);
        self.update_chute(world);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The encased fan block entity at `position`.
#[must_use]
pub fn fan_at(world: &World, position: &BlockPos) -> Option<Arc<EncasedFanBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(position)?)
}

/// Create's `EncasedFanBlock`.
pub struct EncasedFanBlock;

impl BlockMetadata for EncasedFanBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[ENCASED_FAN])
    }
}

impl BlockBehaviour for EncasedFanBlock {
    /// `getStateForPlacement`: faces an adjacent chute first, else connects to
    /// a neighbouring shaft or faces the player.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let face = args.direction.opposite();
        let placed_on = args.position.offset(face.opposite().to_offset());
        let placed_opposite = args.position.offset(face.to_offset());
        let chosen = if chute::is_chute(args.world.get_block_state_id(&placed_on)) {
            face.opposite()
        } else if chute::is_chute(args.world.get_block_state_id(&placed_opposite)) {
            face
        } else {
            let preferred = kinetics::blocks::preferred_facing(args.world, args.position)
                .unwrap_or_else(|| args.player.get_entity().get_facing().to_block_direction());
            if args.player.get_entity().is_sneaking() {
                preferred
            } else {
                preferred.opposite()
            }
        };
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(chosen),
        )
        .unwrap_or(args.block.default_state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
        if let Some(fan) = fan_at(args.world, args.position) {
            fan.block_in_front_changed();
            fan.update_chute(args.world);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(fan) = fan_at(args.world, args.position) {
            fan.block_in_front_changed();
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            let result = wrench::use_on(&args);
            if let Some(fan) = fan_at(args.world, args.position) {
                fan.block_in_front_changed();
                fan.update_chute(args.world);
            }
            return result;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// Nozzle
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NozzleState {
    range: f32,
    pushing: bool,
    entity_ids: Vec<i32>,
}

/// Create's `NozzleBlockEntity`: spreads the fan's airflow radially in all
/// visible directions within the fan's max distance.
pub struct NozzleBlockEntity {
    position: BlockPos,
    state: Mutex<NozzleState>,
    lazy_counter: AtomicI32,
}

impl NozzleBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(NozzleState::default()),
            lazy_counter: AtomicI32::new(0),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let nozzle = Self::new(position);
        let mut state = nozzle
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.range = nbt.get_float("Range").unwrap_or(0.0);
        state.pushing = nbt.get_bool("Pushing").unwrap_or(false);
        drop(state);
        nozzle
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `calcRange`: reads range and push/pull direction from the fan behind it.
    fn calc_range(&self, world: &World) -> (f32, bool) {
        let Some(face) = facing(world.get_block_state_id(&self.position)) else {
            return (0.0, false);
        };
        let fan_pos = self.position.offset(face.opposite().to_offset());
        let Some(fan) = fan_at(world, &fan_pos) else {
            return (0.0, false);
        };
        let speed = fan.speed();
        if speed == 0.0 {
            return (0.0, false);
        }
        let origin = fan.origin_side(world);
        let pushing = air_flow_direction(speed, origin) == Some(origin);
        (max_distance_for(speed), pushing)
    }

    /// `canSee`: ray from entity position to nozzle centre hits this nozzle.
    fn can_see(&self, world: &World, from: Vector3<f64>) -> bool {
        world
            .ray_trace_block(from, self.position.to_centered_f64(), false)
            .is_some_and(|(hit_pos, _, _)| hit_pos == self.position)
    }

    /// `lazyTick` (every 5 ticks): refreshes visible entities within `range`.
    fn lazy_tick(&self, world: &Arc<World>) {
        let (range, pushing) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.range, state.pushing)
        };
        if range == 0.0 {
            return;
        }
        let center = self.position.to_centered_f64();
        let half = f64::from(range) / 2.0;
        let bb = BoundingBox::new(
            center.add_raw(-half, -half, -half),
            center.add_raw(half, half, half),
        );
        let nearby = world.get_entities_at_box(&bb);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entity in nearby {
            let base = entity.get_entity();
            let dist = base.pos.load().sub(&center).length();
            if dist > f64::from(range) || base.is_sneaking() || is_player_creative_flying(&entity) {
                continue;
            }
            let id = base.entity_id;
            if !self.can_see(world, base.pos.load()) {
                state.entity_ids.retain(|other| *other != id);
                continue;
            }
            if !state.entity_ids.contains(&id) {
                state.entity_ids.push(id);
            }
        }
        state.entity_ids.retain(|id| {
            world
                .get_entity_by_id(*id)
                .is_some_and(|e| !e.get_entity().is_removed())
        });
        let overloaded = !pushing && state.entity_ids.len() > 256;
        let doomed = if overloaded {
            std::mem::take(&mut state.entity_ids)
        } else {
            Vec::new()
        };
        drop(state);
        if overloaded {
            world.explode(center, 2.0, ExplosionInteraction::None);
            for id in doomed {
                if let Some(entity) = world.get_entity_by_id(id) {
                    entity.get_entity().remove();
                }
            }
        }
    }
}

impl BlockEntity for NozzleBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        let (next_range, next_pushing) = self.calc_range(world);
        let changed = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let diff =
                (state.range - next_range).abs() > f32::EPSILON || state.pushing != next_pushing;
            if diff {
                state.range = next_range;
                state.pushing = next_pushing;
                if next_range == 0.0 {
                    state.entity_ids.clear();
                }
            }
            diff
        };
        if changed {
            self.sync(world);
        }

        let lazy_now = self.lazy_counter.fetch_add(1, Ordering::Relaxed) + 1 >= ENTITY_SCAN_RATE;
        if lazy_now {
            self.lazy_counter.store(0, Ordering::Relaxed);
            self.lazy_tick(world);
        }

        let (range, pushing, ids) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.range == 0.0 || state.entity_ids.is_empty() {
                return;
            }
            (
                state.range,
                state.pushing,
                std::mem::take(&mut state.entity_ids),
            )
        };

        let center = self.position.to_centered_f64();
        let mut kept = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(entity) = world.get_entity_by_id(id) else {
                continue;
            };
            let base = entity.get_entity();
            let diff = base.pos.load().sub(&center);
            let dist = diff.length();
            if base.is_removed()
                || dist > f64::from(range)
                || base.is_sneaking()
                || is_player_creative_flying(&entity)
            {
                continue;
            }
            kept.push(id);
            if !pushing && dist < 1.5 {
                continue;
            }
            if dist <= 1.0e-6 {
                continue;
            }
            let factor = if entity.get_item_entity().is_some() {
                1.0 / 128.0
            } else {
                1.0 / 32.0
            };
            let sign = if pushing { 1.0 } else { -1.0 };
            let scale = (f64::from(range) - dist) * sign * factor / dist;
            let prev = base.velocity.load();
            base.velocity
                .store(prev.add_raw(diff.x * scale, diff.y * scale, diff.z * scale));
            base.velocity_dirty.store(true, Ordering::Relaxed);
            if let Some(living) = entity.get_living_entity() {
                living.fall_distance.store(0.0);
            }
        }
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entity_ids = kept;
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_float("Range", state.range);
        nbt.put_bool("Pushing", state.pushing);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        NOZZLE
    }

    fn get_position(&self) -> BlockPos {
        self.position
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

/// `NozzleBlock.canSurvive`: a fan sits behind the nozzle facing the same way.
fn nozzle_survives(world: &World, position: &BlockPos, state_id: BlockStateId) -> bool {
    let Some(face) = facing(state_id) else {
        return false;
    };
    let fan_pos = position.offset(face.opposite().to_offset());
    fan_at(world, &fan_pos).is_some_and(|fan| fan.origin_side(world) == face)
}

/// Create's `NozzleBlock`.
pub struct NozzleBlock;

impl BlockMetadata for NozzleBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[NOZZLE])
    }
}

impl BlockBehaviour for NozzleBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let face = args.direction.opposite();
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(face),
        )
        .unwrap_or(args.block.default_state.id)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.world
            .is_some_and(|world| nozzle_survives(world, args.position, args.state.id))
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if !nozzle_survives(
            args.world,
            args.position,
            args.world.get_block_state_id(args.position),
        ) {
            args.world
                .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        // `NozzleBlock.onWrenched` returns FAIL (no rotation); sneaking still picks up.
        if wrench::is_wrench(args.item_stack)
            && args.player.may_build()
            && args.player.get_entity().is_sneaking()
        {
            return wrench::sneaked(
                args.world,
                args.player,
                args.block,
                args.position,
                args.item_stack,
            );
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FAN_PROCESSING_TIME, air_flow_direction, max_distance_for, processing_time_for_count,
    };
    use pumpkin_data::BlockDirection;

    #[test]
    fn fan_distance_and_processing_time_follow_create_curves() {
        assert!((max_distance_for(0.0) - 3.0).abs() < 1.0e-5);
        assert!((max_distance_for(256.0) - 20.0).abs() < 1.0e-5);
        assert!((max_distance_for(-128.0) - 11.5).abs() < 1.0e-5);
        assert_eq!(processing_time_for_count(1), FAN_PROCESSING_TIME + 1);
        assert_eq!(processing_time_for_count(16), FAN_PROCESSING_TIME + 1);
        assert_eq!(processing_time_for_count(17), FAN_PROCESSING_TIME * 2 + 1);
        assert_eq!(processing_time_for_count(64), FAN_PROCESSING_TIME * 4 + 1);
    }

    #[test]
    fn fan_direction_flips_on_negative_axes() {
        assert_eq!(
            air_flow_direction(64.0, BlockDirection::East),
            Some(BlockDirection::East)
        );
        assert_eq!(
            air_flow_direction(64.0, BlockDirection::West),
            Some(BlockDirection::East)
        );
        assert_eq!(
            air_flow_direction(-64.0, BlockDirection::West),
            Some(BlockDirection::West)
        );
        assert_eq!(air_flow_direction(0.0, BlockDirection::Up), None);
    }
}
