//! Simulated's lasers: a pointer that throws a beam of a colour, a sensor
//! the beam lands on, and an optical sensor that sees the block its beam
//! lands on.
//!
//! The pointer's beam is as long as its range says, and carries the signal
//! the pointer gets; the sensor gives that signal out, by its colour filter.
//! The optical sensor gives more the closer the block in front of it is, and
//! powers only when that block passes its filter.
//! Ported from `S:content.blocks.lasers` (Create: Aeronautics' Simulated, MIT
//! licensed) on Create's `DirectedDirectionalBlock`. `S:` is
//! `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::FacingExt;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, EmitsRedstonePowerArgs, GetRedstonePowerArgs,
    GetStateForNeighborUpdateArgs, OnNeighborUpdateArgs, OnPlaceArgs, OnShortInteractArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{
    bool_str, direction_name, facing_of, flag, set_flag, set_props,
};
use crate::mods::create::logistics::filter::{self, FilteringBehaviour};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::world::World;

/// The pointer's block entity type, as the clients name it.
pub const POINTER: &str = "simulated:laser_pointer";
/// The sensor block, and its block entity type as the clients name it (an
/// older name than the block's).
pub const SENSOR: &str = "simulated:laser_sensor";
pub const SENSOR_ENTITY: &str = "simulated:ir_sensor";
/// The optical sensor's block entity type, as the clients name it.
pub const OPTICAL: &str = "simulated:optical_sensor";

/// `SimBlockConfigs.laserPointerRange`: the pointer's range, and its top.
const POINTER_RANGE_MAX: i32 = 100;

/// `SimBlockConfigs.opticalSensorRange`: the optical sensor's range, and
/// its top.
const OPTICAL_RANGE_MAX: i32 = 15;

/// `AbstractLaserBlockEntity.gatherStartAndEnd`: the optical sensor's beam
/// reaches this far past its range.
const OPTICAL_REACH: f64 = 0.5;

/// `SimColors.MEDIA_OURPLE`: `Color(188, 118, 255).getRGB()`.
const MEDIA_OURPLE: i32 = 0xFFBC76FFu32 as i32;

/// `LaserSensorBlockEntity.MAX_COOLDOWN`: the ticks a sensor waits between
/// two changes of whether it is powered.
const SENSOR_MAX_COOLDOWN: i32 = 3;

/// `SimTags.Items.LASER_POINTER_LENS` and `LASER_POINTER_RAINBOW`.
const LENS_TAG: &str = "simulated:laser_point_lens";
const RAINBOW_TAG: &str = "simulated:laser_point_rainbow";

/// Which laser a block entity is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pointer,
    Sensor,
    Optical,
}

impl Kind {
    fn of(name: &str) -> Self {
        match name {
            SENSOR_ENTITY => Self::Sensor,
            OPTICAL => Self::Optical,
            _ => Self::Pointer,
        }
    }
}

/// `DirectedDirectionalBlock.getTargetDirection`: up from the ceiling, down
/// from the floor, else the way it faces.
fn target_direction(state: BlockStateId) -> Option<BlockDirection> {
    match mods::state_prop(state, "target")? {
        "ceiling" => Some(BlockDirection::Up),
        "floor" => Some(BlockDirection::Down),
        _ => facing_of(state),
    }
}

/// `DirectedDirectionalBlock.canSurvive`: on a block with a sturdy face
/// where its target looks.
fn attached(
    world: &dyn pumpkin_world::world::BlockAccessor,
    state: BlockStateId,
    position: &BlockPos,
) -> bool {
    target_direction(state).is_some_and(|target| {
        let support = position.offset(target.opposite().to_offset());
        world.get_block_state(&support).is_side_solid(target)
    })
}

/// `LaserSensorBlock.getStateForPlacement` and `OpticalSensorBlock`'s: a
/// ceiling or floor plate, facing the way the player looks (`reversed` for
/// the optical sensor, which faces the other way), or a wall plate facing
/// the player unless they sneak.
fn sensor_on_place(args: &OnPlaceArgs<'_>, reversed: bool) -> BlockStateId {
    let entity = args.player.get_entity();
    let look = entity.get_entity_facing_order()[0].to_block_direction();
    let preferred = if entity.is_sneaking() {
        look
    } else {
        look.opposite()
    };
    let mut horizontal = entity.get_horizontal_facing().to_block_direction();
    if reversed {
        horizontal = horizontal.opposite();
    }
    let (target, facing) = match preferred {
        BlockDirection::Up => ("ceiling", horizontal),
        BlockDirection::Down => ("floor", horizontal),
        _ => ("wall", preferred),
    };
    set_props(
        args.block,
        args.block.default_state.id,
        &[
            ("target", target),
            ("facing", direction_name(facing)),
            ("powered", "false"),
        ],
    )
}

/// `DirectedDirectionalBlock.getRotatedBlockState`: from above or below the
/// wrench is the plain one; on a side the way the plate looks turns a
/// quarter about that side, the other way on a negative face, and the
/// target follows.
fn directed_rotated(
    block: &Block,
    state: BlockStateId,
    targeted: BlockDirection,
) -> Option<BlockStateId> {
    if targeted.to_axis() == pumpkin_data::block_properties::Axis::Y {
        return wrench::rotated(block, state, targeted);
    }
    let current = target_direction(state)?;
    let mut next = current.clockwise_around(targeted.to_axis());
    if matches!(
        targeted,
        BlockDirection::Down | BlockDirection::North | BlockDirection::West
    ) {
        next = next.opposite();
    }
    let (target, facing) = match next {
        BlockDirection::Up => ("ceiling", None),
        BlockDirection::Down => ("floor", None),
        _ => ("wall", Some(direction_name(next))),
    };
    Some(set_props(
        block,
        state,
        &[
            ("target", target),
            (
                "facing",
                facing.unwrap_or_else(|| mods::state_prop(state, "facing").unwrap_or("north")),
            ),
        ],
    ))
}

/// The side a filter or a value box is active on: the face the plate faces
/// when it is a ceiling or floor plate, the top when it is on a wall.
fn active_side(state: BlockStateId) -> Option<BlockDirection> {
    match mods::state_prop(state, "target")? {
        "ceiling" | "floor" => facing_of(state),
        _ => Some(BlockDirection::Up),
    }
}

/// `FilterValueBoxTransform.isSideActive`.
fn filter_side_active(state: BlockStateId, side: BlockDirection) -> bool {
    active_side(state).is_some_and(|active| active.to_axis() == side.to_axis())
}

/// A dye's text colour, as `DyeColor.getTextColor` gives it.
fn dye_text_color(colour: &str) -> Option<i32> {
    pumpkin_data::dye_color::DyeColor::by_name(colour).map(|dye| dye.text_color() as i32)
}

/// What a laser remembers: the pointer's colour, range and signal; the
/// sensor's signal; the optical sensor's range, the block it sees and how
/// far off it is, and its text's opacity.
struct LaserData {
    /// `ScrollValue`.
    range: i32,
    laser_color: i32,
    rainbow: bool,
    best_power: i32,
    hit_pos: Option<Vector3<f64>>,
    current_power: i32,
    next_power: i32,
    tracked_power: i32,
    update_cooldown: i32,
    closest_hit_distance: f64,
    tracked_hit_distance: f64,
    hit_block: BlockStateId,
    ray_distance: f64,
    last_ray_distance: f64,
    opacity: f32,
}

impl LaserData {
    fn new(kind: Kind) -> Self {
        let range = match kind {
            Kind::Pointer => POINTER_RANGE_MAX,
            Kind::Optical => OPTICAL_RANGE_MAX,
            Kind::Sensor => 0,
        };
        let reach = f64::from(range) + OPTICAL_REACH;
        Self {
            range,
            laser_color: MEDIA_OURPLE,
            rainbow: false,
            best_power: 0,
            hit_pos: None,
            current_power: 0,
            next_power: 0,
            tracked_power: 0,
            update_cooldown: 0,
            closest_hit_distance: f64::MAX,
            tracked_hit_distance: f64::MAX,
            hit_block: BlockStateId::default(),
            ray_distance: reach,
            last_ray_distance: reach,
            opacity: 1.0,
        }
    }
}

/// The laser at `position`.
fn laser_at(world: &World, position: &BlockPos) -> Option<Arc<LaserBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// `AbstractLaserBlockEntity.gatherStartAndEnd`: from the middle of the face
/// the laser looks at, out as far as its beam reaches.
fn beam(
    position: &BlockPos,
    direction: BlockDirection,
    length: f64,
) -> (Vector3<f64>, Vector3<f64>) {
    let normal = direction.to_offset().to_f64();
    let start = position.0.to_f64() + Vector3::new(0.5, 0.5, 0.5) + normal.multiply(0.5, 0.5, 0.5);
    (start, start + normal.multiply(length, length, length))
}

/// The laser's range, by its kind.
fn range_of(nbt: &NbtCompound, kind: Kind) -> i32 {
    let top = match kind {
        Kind::Pointer => POINTER_RANGE_MAX,
        Kind::Optical => OPTICAL_RANGE_MAX,
        Kind::Sensor => 1,
    };
    nbt.get_int("ScrollValue").unwrap_or(top).clamp(1, top)
}

/// Simulated's `LaserPointerBlockEntity`, `LaserSensorBlockEntity` and
/// `OpticalSensorBlockEntity`, which share a beam and, the two sensors, a
/// filter slot.
pub struct LaserBlockEntity {
    kind: Kind,
    position: BlockPos,
    data: Mutex<LaserData>,
    /// The sensors' `FilteringBehaviour`.
    filter: FilteringBehaviour,
}

impl LaserBlockEntity {
    /// A fresh laser of `kind` at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(kind: &'static str, position: BlockPos) -> Self {
        let kind = Kind::of(kind);
        Self {
            kind,
            position,
            data: Mutex::new(LaserData::new(kind)),
            filter: FilteringBehaviour::new(),
        }
    }

    pub(in crate::mods::simulated) fn read(
        kind: &'static str,
        nbt: &NbtCompound,
        position: BlockPos,
    ) -> Self {
        let laser = Self::new(kind, position);
        {
            let mut data = laser.lock();
            data.range = range_of(nbt, laser.kind);
            match laser.kind {
                Kind::Pointer => {
                    data.laser_color = nbt.get_int("LaserColor").unwrap_or(MEDIA_OURPLE);
                    data.best_power = nbt.get_int("BestPower").unwrap_or(0);
                    data.rainbow = nbt.get_bool("Rainbow").unwrap_or(false);
                    if let Some(NbtTag::List(parts)) = nbt.get("HitPos")
                        && let [NbtTag::Double(x), NbtTag::Double(y), NbtTag::Double(z)] =
                            parts.as_slice()
                    {
                        data.hit_pos = Some(Vector3::new(*x, *y, *z));
                    }
                }
                Kind::Sensor => {
                    data.current_power = nbt.get_int("CurrentPower").unwrap_or(0);
                    data.update_cooldown = nbt
                        .get_int("UpdateCooldown")
                        .unwrap_or(0)
                        .clamp(0, SENSOR_MAX_COOLDOWN);
                }
                Kind::Optical => {
                    data.opacity = nbt.get_float("Opacity").unwrap_or(1.0).clamp(0.0, 1.0);
                    let reach = f64::from(data.range) + OPTICAL_REACH;
                    data.ray_distance = reach;
                    data.last_ray_distance = reach;
                }
            }
        }
        laser.filter.read_nbt(nbt);
        laser
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LaserData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `sendData`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `getDirection`: the optical sensor by its target, the others by the
    /// way they face.
    fn direction(&self, world: &World) -> Option<BlockDirection> {
        let state = world.get_block_state_id(&self.position);
        if self.kind == Kind::Optical {
            target_direction(state)
        } else {
            facing_of(state)
        }
    }

    /// `getPower`: the pointer's signal, the other way round when inverted.
    /// It runs on data already locked, since the tick reads it under its own
    /// guard.
    fn power_of(data: &LaserData, world: &World, position: &BlockPos) -> i32 {
        if flag(world.get_block_state_id(position), "inverted") {
            15 - data.best_power
        } else {
            data.best_power
        }
    }

    /// `LaserPointerBlockEntity.tick`: the beam reaches as far as the range
    /// says while the pointer has a signal, and a sensor it lands on, facing
    /// it and passing its colour filter, hears of it.
    fn tick_pointer(self: &Arc<Self>, world: &Arc<World>) {
        let current = i32::from(crate::block::blocks::redstone::best_neighbor_signal(
            world,
            &self.position,
        ));
        let (length, power, color, rainbow) = {
            let mut data = self.lock();
            if current != data.best_power {
                data.best_power = current;
                drop(data);
                self.sync(world);
                data = self.lock();
            }
            (
                f64::from(data.range),
                Self::power_of(&data, world, &self.position),
                data.laser_color,
                data.rainbow,
            )
        };
        let Some(direction) = self.direction(world) else {
            return;
        };
        let (start, end) = beam(&self.position, direction, length);
        let hit = cast_ray(world, start, end, direction);
        let new_hit = (power != 0 && !hit.blocked_by_entity)
            .then(|| hit.block.as_ref().map(|(_, _, at)| *at))
            .flatten();
        if self.lock().hit_pos != new_hit {
            self.lock().hit_pos = new_hit;
            self.sync(world);
        }
        if power == 0 || hit.blocked_by_entity {
            return;
        }
        let Some((at, face, hit_pos)) = hit.block else {
            return;
        };
        let Some(sensor) = laser_at(world, &at) else {
            return;
        };
        if sensor.kind != Kind::Sensor {
            return;
        }
        let sensor_state = world.get_block_state_id(&at);
        // `checkAndUpdateSensor`: the beam must land on the face the sensor
        // looks at, in a colour its filter takes.
        if target_direction(sensor_state) != Some(face) || !sensor.filter_color(color, rainbow) {
            return;
        }
        // `updateHitSensor`: the distance from the beam's end to the hit.
        sensor.update_from_pointer(end.sub(&hit_pos).length(), power);
    }

    /// `LaserSensorBlockEntity.tick`: the signal follows what the pointers
    /// gave it last tick, with a pause between turning on and off.
    fn tick_sensor(&self, world: &Arc<World>) {
        let toggles = {
            let mut data = self.lock();
            if data.current_power == data.next_power
                || ((data.current_power == 0) != (data.next_power == 0) && data.update_cooldown > 0)
            {
                None
            } else {
                // The neighbours read the new power as the state changes, so
                // it goes in first.
                let toggles = (data.current_power == 0) != (data.next_power == 0);
                data.current_power = data.next_power;
                Some((data.next_power, toggles))
            }
        };
        if let Some((next, toggles)) = toggles {
            let state = world.get_block_state_id(&self.position);
            if let Some(on) = set_flag(Block::from_state_id(state), state, "powered", next > 0) {
                world.set_block_state(
                    &self.position,
                    on,
                    pumpkin_world::world::BlockFlags::NOTIFY_ALL,
                );
            }
            world.update_neighbors(&self.position, None);
            if toggles {
                self.lock().update_cooldown = SENSOR_MAX_COOLDOWN;
            }
        }
        let mut data = self.lock();
        if data.update_cooldown > 0 {
            data.update_cooldown -= 1;
        }
        data.next_power = data.tracked_power;
        data.tracked_power = 0;
        data.closest_hit_distance = data.tracked_hit_distance;
        data.tracked_hit_distance = f64::MAX;
    }

    /// `OpticalSensorBlockEntity.tick`: the beam lands on a block; the
    /// sensor powers while that block passes its filter, and says how far
    /// off it is.
    fn tick_optical(&self, world: &Arc<World>) {
        let Some(direction) = self.direction(world) else {
            return;
        };
        let length = f64::from(self.lock().range) + OPTICAL_REACH;
        let (start, end) = beam(&self.position, direction, length);
        let (ray_distance, passed, hit_block) = match clip_beam(world, &start, &end, direction) {
            Some((at, _, hit_pos)) => {
                let state = world.get_block_state_id(&at);
                let passed = self.filter_passes(world, state);
                // `tick`: how far the beam reaches before it lands.
                (
                    hit_pos.sub(&start).length(),
                    passed,
                    if passed {
                        state
                    } else {
                        BlockStateId::default()
                    },
                )
            }
            None => (length, false, BlockStateId::default()),
        };
        let state = world.get_block_state_id(&self.position);
        let mut data = self.lock();
        let changed = data.last_ray_distance != ray_distance || flag(state, "powered") != passed;
        data.ray_distance = ray_distance;
        data.last_ray_distance = ray_distance;
        data.hit_block = hit_block;
        drop(data);
        if changed && let Some(on) = set_flag(Block::from_state_id(state), state, "powered", passed)
        {
            world.set_block_state(
                &self.position,
                on,
                pumpkin_world::world::BlockFlags::NOTIFY_ALL,
            );
            world.update_neighbors(&self.position, None);
        }
    }

    /// `checkFilter`: the block the beam lands on against the filter item,
    /// which takes any block when empty.
    fn filter_passes(&self, world: &World, state: BlockStateId) -> bool {
        let filter = self.filter.filter();
        if filter.is_empty() {
            return true;
        }
        if state.to_state().is_air() {
            return false;
        }
        let Some(item) = Item::from_id(Block::from_state_id(state).item_id) else {
            return false;
        };
        let _ = world;
        self.filter.test(&ItemStack::new(1, item))
    }

    /// `updateFromPointer`.
    fn update_from_pointer(&self, distance: f64, direct_power: i32) {
        let mut data = self.lock();
        data.tracked_hit_distance = data.tracked_hit_distance.min(distance);
        data.tracked_power = data.tracked_power.max(direct_power);
    }

    /// `filterColor`: an empty filter takes any beam; the rainbow item takes
    /// a rainbow beam; a lens or a dye takes a beam of its colour.
    fn filter_color(&self, test_color: i32, rainbow: bool) -> bool {
        let stack = self.filter.filter();
        if stack.is_empty() {
            return true;
        }
        let rainbow_item = mods::item_has_tag(stack.item, RAINBOW_TAG);
        if rainbow_item && rainbow {
            return true;
        }
        if rainbow_item != rainbow {
            return false;
        }
        let color = if mods::item_has_tag(stack.item, LENS_TAG) {
            Some(MEDIA_OURPLE)
        } else {
            crate::mods::aeronautics::envelope::dye_colour(&stack).and_then(dye_text_color)
        };
        test_color == color.unwrap_or(-1)
    }
}

/// `Level.clip` along a beam, on the blocks' outline shapes as a
/// `ClipContext.Block.VISUAL` clip reads them. Vanilla's `AABB.clip` only
/// counts a face the beam crosses after its start, so a laser never hits its
/// own block nor a block flush with the face its beam starts on, and its
/// hit position is exact; Pumpkin's raycast reports a shape the beam starts
/// in. A beam runs along an axis, so its voxels are one step apart.
fn clip_beam(
    world: &World,
    start: &Vector3<f64>,
    end: &Vector3<f64>,
    direction: BlockDirection,
) -> Option<(BlockPos, BlockDirection, Vector3<f64>)> {
    let delta = end.sub(start);
    let mut voxel = BlockPos::floored(start.x, start.y, start.z);
    for _ in 0..=delta.length().ceil() as i32 {
        let corner = voxel.0.to_f64();
        let mut best: Option<(f64, BlockDirection)> = None;
        for shape in world
            .get_block_state(&voxel)
            .get_block_outline_shapes_at(&voxel)
        {
            let (min, max) = (shape.min.add(&corner), shape.max.add(&corner));
            if let Some(hit) = clip_box(start, &delta, &min, &max)
                && best.is_none_or(|(t, _)| hit.0 < t)
            {
                best = Some(hit);
            }
        }
        if let Some((t, face)) = best {
            return Some((voxel, face, start.add(&delta.multiply(t, t, t))));
        }
        voxel = voxel.offset(direction.to_offset());
    }
    None
}

/// `AABB.getDirection` and `clipPoint`: where the beam enters the box, and
/// through which face, as the smallest crossing ahead of the beam's start.
fn clip_box(
    from: &Vector3<f64>,
    delta: &Vector3<f64>,
    min: &Vector3<f64>,
    max: &Vector3<f64>,
) -> Option<(f64, BlockDirection)> {
    /// `clipPoint`'s tolerance on the other two axes.
    const EDGE: f64 = 1.0e-7;
    let mut best: Option<(f64, BlockDirection)> = None;
    for (axis, run) in [(0usize, delta.x), (1, delta.y), (2, delta.z)] {
        if run.abs() <= EDGE {
            continue;
        }
        let (face, edge) = match (axis, run > 0.0) {
            (0, true) => (BlockDirection::West, min.x),
            (0, false) => (BlockDirection::East, max.x),
            (1, true) => (BlockDirection::Down, min.y),
            (1, false) => (BlockDirection::Up, max.y),
            (2, true) => (BlockDirection::North, min.z),
            _ => (BlockDirection::South, max.z),
        };
        let origin = [from.x, from.y, from.z];
        let runs = [delta.x, delta.y, delta.z];
        let lows = [min.x, min.y, min.z];
        let highs = [max.x, max.y, max.z];
        let t = (edge - origin[axis]) / run;
        // The crossing has to lie strictly within the beam, and on the face.
        if t > 0.0
            && t < 1.0
            && best.is_none_or(|(best_t, _)| t < best_t)
            && [(axis + 1) % 3, (axis + 2) % 3].into_iter().all(|other| {
                let at = origin[other] + t * runs[other];
                lows[other] - EDGE < at && at < highs[other] + EDGE
            })
        {
            best = Some((t, face));
        }
    }
    best
}

/// `LaserBehaviour.castRay`: whether something standing in the beam is
/// closer than the block it lands on.
fn cast_ray(
    world: &Arc<World>,
    start: Vector3<f64>,
    end: Vector3<f64>,
    direction: BlockDirection,
) -> BeamHit {
    let block = clip_beam(world, &start, &end, direction);
    let block_distance = block
        .as_ref()
        .map_or(f64::MAX, |(_, _, at)| at.sub(&start).length());
    let blocked_by_entity = world
        .ray_trace_entities(start, end)
        .into_iter()
        .filter(|(entity, _, _)| !entity.is_spectator())
        .any(|(_, _, distance)| distance < block_distance);
    BeamHit {
        block,
        blocked_by_entity,
    }
}

/// What a beam finds: the block it stops at, and whether an entity stands
/// in it before that.
struct BeamHit {
    block: Option<(BlockPos, BlockDirection, Vector3<f64>)>,
    blocked_by_entity: bool,
}

impl BlockEntity for LaserBlockEntity {
    /// `tick`.
    fn tick(&self, world: &Arc<World>) {
        let Some(me) = laser_at(world, &self.position) else {
            return;
        };
        match self.kind {
            Kind::Pointer => me.tick_pointer(world),
            Kind::Sensor => me.tick_sensor(world),
            Kind::Optical => me.tick_optical(world),
        }
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        if matches!(self.kind, Kind::Pointer | Kind::Optical) {
            nbt.put_int("ScrollValue", data.range);
        }
        match self.kind {
            Kind::Pointer => {
                nbt.put_int("LaserColor", data.laser_color);
                nbt.put_int("BestPower", data.best_power);
                nbt.put_bool("Rainbow", data.rainbow);
                let at = data.hit_pos.unwrap_or(Vector3::new(0.0, 0.0, 0.0));
                nbt.put_list(
                    "HitPos",
                    vec![
                        NbtTag::Double(at.x),
                        NbtTag::Double(at.y),
                        NbtTag::Double(at.z),
                    ],
                );
            }
            Kind::Sensor => {
                nbt.put_int("CurrentPower", data.current_power);
                nbt.put_int("UpdateCooldown", data.update_cooldown);
                drop(data);
                self.filter.write_nbt(nbt);
            }
            Kind::Optical => {
                nbt.put_float("Opacity", data.opacity);
                drop(data);
                self.filter.write_nbt(nbt);
            }
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(POINTER, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        match self.kind {
            Kind::Pointer => POINTER,
            Kind::Sensor => SENSOR_ENTITY,
            Kind::Optical => OPTICAL,
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `sendData`: the client draws the beam by what the laser remembers.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `LaserPointerBlock`, a `DirectionalBlock` with a signal.
pub struct LaserPointerBlock;

impl BlockMetadata for LaserPointerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[POINTER])
    }
}

impl BlockBehaviour for LaserPointerBlock {
    /// `getStateForPlacement`: facing the player, unless they sneak; powered
    /// as the neighbours have it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let look = entity.get_entity_facing_order()[0].to_block_direction();
        let facing = if entity.is_sneaking() {
            look
        } else {
            look.opposite()
        };
        let powered = crate::block::blocks::redstone::block_receives_redstone_power(
            args.world,
            args.position,
        );
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("powered", bool_str(powered)),
                ("inverted", "false"),
            ],
        )
    }

    /// `neighborChanged`: `POWERED` follows the neighbours.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = crate::block::blocks::redstone::block_receives_redstone_power(
            args.world,
            args.position,
        );
        if let Some(next) = set_flag(args.block, state, "powered", powered) {
            args.world.set_block_state(
                args.position,
                next,
                pumpkin_world::world::BlockFlags::NOTIFY_ALL,
            );
        }
    }

    /// `useItemOn`: a dye, a lens or a rainbow item sets the beam's colour;
    /// the wrench on the face it looks at flips it, elsewhere turns it.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let state = args.world.get_block_state_id(args.position);
            let axis = facing_of(state).map(|facing| facing.to_axis());
            if axis != Some(args.hit.face.to_axis()) {
                return wrench::use_on(&args);
            }
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            if let Some(next) = set_flag(args.block, state, "inverted", !flag(state, "inverted")) {
                args.world.set_block_state(
                    args.position,
                    next,
                    pumpkin_world::world::BlockFlags::NOTIFY_ALL,
                );
            }
            return BlockActionResult::SuccessServer;
        }
        let Some(pointer) = laser_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let (color, rainbow) =
            if let Some(colour) = crate::mods::aeronautics::envelope::dye_colour(args.item_stack) {
                (dye_text_color(colour), pointer.lock().rainbow)
            } else if mods::item_has_tag(args.item_stack.item, LENS_TAG) {
                (Some(MEDIA_OURPLE), false)
            } else if mods::item_has_tag(args.item_stack.item, RAINBOW_TAG) {
                (None, true)
            } else {
                return BlockActionResult::PassToDefaultBlockAction;
            };
        let mut data = pointer.lock();
        let colour_changed = color.is_some_and(|color| color != data.laser_color);
        if !colour_changed && rainbow == data.rainbow {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if let Some(color) = color {
            data.laser_color = color;
        }
        data.rainbow = rainbow;
        drop(data);
        args.world.play_sound_fine(
            Sound::ItemDyeUse,
            SoundCategory::Players,
            &args.position.to_centered_f64(),
            0.3,
            1.0,
        );
        pointer.sync(args.world);
        BlockActionResult::SuccessServer
    }

    /// `ScrollValueBehaviour.setValue`: the range, 1 to the top.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if args.behaviour != 0 {
            return;
        }
        let Some(pointer) = laser_at(args.world, args.position) else {
            return;
        };
        let value = args.settings.value.clamp(1, POINTER_RANGE_MAX);
        let changed = pointer.lock().range != value;
        pointer.lock().range = value;
        if changed {
            feedback_sound(args.world, args.position);
            pointer.sync(args.world);
        }
    }
}

/// The two directed lasers' block behaviour: a `DirectedDirectionalBlock`
/// with `POWERED`, a filter slot on its active side and, for the optical
/// sensor, a range and a dye-able text.
macro_rules! directed_laser_block {
    ($block:ident, $name:expr, $kind:expr) => {
        pub struct $block;

        impl BlockMetadata for $block {
            fn ids() -> Box<[BlockId]> {
                crate::mods::ported_blocks("simulated", &[$name])
            }
        }

        impl BlockBehaviour for $block {
            fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
                sensor_on_place(&args, $kind == Kind::Optical)
            }

            fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
                attached(args.block_accessor, args.state.id, args.position)
            }

            /// `updateShape`: off its support, it goes.
            fn get_state_for_neighbor_update(
                &self,
                args: GetStateForNeighborUpdateArgs<'_>,
            ) -> BlockStateId {
                if target_direction(args.state_id)
                    .is_some_and(|target| target.opposite() == args.direction)
                    && !attached(args.world, args.state_id, args.position)
                {
                    return Block::AIR.default_state.id;
                }
                args.state_id
            }

            /// `useItemOn`: the wrench turns it the directed way; on the
            /// optical sensor a grey dye sets how opaque its text is.
            fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
                if wrench::is_wrench(args.item_stack) {
                    if args.player.get_entity().is_sneaking() {
                        return wrench::use_on(&args);
                    }
                    if !args.player.may_build() {
                        return BlockActionResult::PassToDefaultBlockAction;
                    }
                    let state = args.world.get_block_state_id(args.position);
                    let Some(turned) = directed_rotated(args.block, state, *args.hit.face) else {
                        return BlockActionResult::PassToDefaultBlockAction;
                    };
                    if !wrench::lives(args.world, args.block, turned, args.position) {
                        return BlockActionResult::Pass;
                    }
                    let turned = args
                        .world
                        .update_from_neighbor_shapes(turned, args.position);
                    return wrench::apply(args.world, args.block, args.position, state, turned);
                }
                if $kind == Kind::Optical
                    && let Some(laser) = laser_at(args.world, args.position)
                    && let Some(colour) =
                        crate::mods::aeronautics::envelope::dye_colour(args.item_stack)
                    && let Some(text) = dye_text_color(colour)
                {
                    // Only a grey dye changes how opaque the text is.
                    let (red, green, blue) = ((text >> 16) & 0xFF, (text >> 8) & 0xFF, text & 0xFF);
                    if red == green && green == blue {
                        let opacity = f32::from(u8::try_from(red).unwrap_or(u8::MAX)) / 255.0;
                        laser.lock().opacity = opacity * opacity;
                        args.world.play_sound_fine(
                            Sound::ItemDyeUse,
                            SoundCategory::Players,
                            &args.position.to_centered_f64(),
                            0.3,
                            1.0,
                        );
                        laser.sync(args.world);
                        return BlockActionResult::SuccessServer;
                    }
                }
                BlockActionResult::PassToDefaultBlockAction
            }

            /// `FilteringBehaviour.onShortInteract`: the filter slot takes a
            /// dye, a lens or a rainbow item, or clears with nothing in hand.
            fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
                let state = args.world.get_block_state_id(args.position);
                if !filter_side_active(state, args.side) {
                    return BlockActionResult::PassToDefaultBlockAction;
                }
                let Some(laser) = laser_at(args.world, args.position) else {
                    return BlockActionResult::PassToDefaultBlockAction;
                };
                let held = args.player.inventory().get_stack_in_hand(args.hand);
                if !filter::can_short_interact(&held) {
                    return BlockActionResult::PassToDefaultBlockAction;
                }
                let valid = held.is_empty()
                    || crate::mods::aeronautics::envelope::dye_colour(&held).is_some()
                    || mods::item_has_tag(held.item, LENS_TAG)
                    || mods::item_has_tag(held.item, RAINBOW_TAG);
                if !valid {
                    // `setFilter` refuses it: the player hears and sees so.
                    args.player.send_system_message_raw(
                        &TextComponent::translate("create.logistics.filter.invalid_item", []),
                        true,
                    );
                    args.world.play_sound_fine(
                        Sound::BlockNoteBlockBass,
                        SoundCategory::Players,
                        &args.position.to_centered_f64(),
                        1.0,
                        0.5,
                    );
                    return BlockActionResult::SuccessServer;
                }
                laser.filter.set_filter(held.clone());
                laser.sync(args.world);
                BlockActionResult::SuccessServer
            }

            /// `ScrollValueBehaviour.setValue`: the optical sensor's range.
            fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
                if $kind != Kind::Optical || args.behaviour != 0 {
                    return;
                }
                let Some(laser) = laser_at(args.world, args.position) else {
                    return;
                };
                let value = args.settings.value.clamp(1, OPTICAL_RANGE_MAX);
                let changed = laser.lock().range != value;
                laser.lock().range = value;
                if changed {
                    feedback_sound(args.world, args.position);
                    laser.sync(args.world);
                }
            }

            /// `canConnectRedstone`: every side but the one it looks away
            /// from.
            fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
                facing_of(args.state.id).is_some_and(|facing| facing.opposite() != args.direction)
            }

            /// `getSignal`.
            fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
                let Some(laser) = laser_at(args.world, args.position) else {
                    return 0;
                };
                match $kind {
                    Kind::Sensor => laser.lock().current_power.clamp(0, 15) as u8,
                    Kind::Optical => {
                        // `isSignalSource` is `POWERED`, and the block the beam
                        // points at gets nothing.
                        if !flag(args.state.id, "powered")
                            || facing_of(args.state.id)
                                .is_some_and(|facing| facing.opposite() == args.direction)
                        {
                            return 0;
                        }
                        let data = laser.lock();
                        let length = f64::from(data.range) + OPTICAL_REACH;
                        ((length - data.ray_distance) * (15.0 / length)).round() as u8
                    }
                    Kind::Pointer => 0,
                }
            }

            /// `commonCheckWeakPower`.
            fn should_check_weak_power(&self, _state: &pumpkin_data::BlockState) -> bool {
                false
            }
        }
    };
}

directed_laser_block!(LaserSensorBlock, SENSOR, Kind::Sensor);
directed_laser_block!(OpticalSensorBlock, OPTICAL, Kind::Optical);
