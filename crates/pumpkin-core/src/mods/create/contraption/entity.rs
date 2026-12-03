//! Create's `ControlledContraptionEntity` (`create:stationary_contraption`)
//! and `BearingContraption`.
//!
//! A bearing's moving contraption is an entity of its own, not a physics
//! sub-level: the client's bearing attaches to it by `ControllerRelative`,
//! turns it at the bearing's exact angle and speed, and discards it the
//! moment the bearing breaks or disassembles. `C:` is
//! `com.simibubi.create.content.contraptions`.

use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::block_rotation::Rotation;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::meta_data_type::MetaDataType;
use pumpkin_data::mods;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data::{TrackedData, TrackedId};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CCustomPayload, Metadata};
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;
use rustc_hash::{FxHashMap, FxHashSet};

use super::gather::Gathered;
use super::{facing_of, transform};
use crate::block::entities::block_entity_from_nbt;
use crate::entity::living::LivingEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::mods::create::kinetics::{self, breaking, saw};
use crate::mods::glue::{GlueEntity, GlueKind, with_glue_by_id};
use crate::net::bedrock::BedrockClient;
use crate::server::Server;
use crate::world::World;
use crate::world::sublevel::attachment;

/// `AllEntityTypes.CONTROLLED_CONTRAPTION`.
pub const CONTRAPTION_ENTITY: &str = "create:stationary_contraption";
/// `AllPackets.CONTRAPTION_STALL`.
const CONTRAPTION_STALL: &str = "create:contraption_stall";
/// `AllPackets.CONTRAPTION_DISASSEMBLE`.
const CONTRAPTION_DISASSEMBLE: &str = "create:contraption_disassemble";
/// `AbstractContraptionEntity.STALLED`: the first synched data entry after
/// vanilla `Entity`'s 0..=7.
const DATA_STALLED: TrackedData = TrackedData::new(TrackedId(8), MetaDataType::BOOLEAN);

/// One block carried by a contraption, relative to its anchor.
struct ContraptionBlock {
    local_pos: BlockPos,
    state_id: BlockStateId,
    /// Full server block entity NBT, restored on disassembly.
    nbt: Option<NbtCompound>,
    /// Client sync tag sent in the spawn packet so client visuals match.
    update_tag: Option<NbtCompound>,
}

/// Which `MovementBehaviour` an actor runs on a contraption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorKind {
    Drill,
    Saw,
}

impl ActorKind {
    fn from_block(block: &Block) -> Option<Self> {
        match block.name {
            "create:mechanical_drill" => Some(Self::Drill),
            "create:mechanical_saw" => Some(Self::Saw),
            _ => None,
        }
    }
}

/// Create's `MovementContext` for one block-breaking actor on a contraption.
struct ActorState {
    local_pos: BlockPos,
    state_id: BlockStateId,
    kind: ActorKind,
    position: Option<Vector3<f64>>,
    motion: Vector3<f64>,
    relative_motion: Vector3<f64>,
    first_movement: bool,
    stall: bool,
    stationary_timer: i32,
    breaker_id: i32,
    breaking_pos: Option<BlockPos>,
    progress: i32,
    ticks_until_next_progress: i32,
}

impl ActorState {
    fn new(local_pos: BlockPos, state_id: BlockStateId, kind: ActorKind) -> Self {
        Self {
            local_pos,
            state_id,
            kind,
            position: None,
            motion: Vector3::new(0.0, 0.0, 0.0),
            relative_motion: Vector3::new(0.0, 0.0, 0.0),
            first_movement: true,
            stall: false,
            stationary_timer: 0,
            breaker_id: breaking::next_breaker_id(),
            breaking_pos: None,
            progress: 0,
            ticks_until_next_progress: 0,
        }
    }
}

/// Create's `StructureTransform`, snapped to the nearest quarter turn on one
/// axis for placing a contraption back into the world.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructureTransform {
    pub offset: BlockPos,
    pub angle: i32,
    pub axis: Axis,
    pub rotation: Rotation,
}

impl StructureTransform {
    /// `StructureTransform(BlockPos, float, float, float)` for a single axis.
    #[must_use]
    pub fn from_angle(offset: BlockPos, axis: Axis, raw_angle: f32) -> Self {
        let mut angle = ((raw_angle / 90.0).round() as i32 * 90) % 360;
        if angle < -90 {
            angle += 360;
        }
        let rotation = match angle {
            -90 | 270 => Rotation::Clockwise90,
            90 => Rotation::CounterClockwise90,
            180 => Rotation::Rotate180,
            _ => Rotation::None,
        };
        Self {
            offset,
            angle,
            axis,
            rotation,
        }
    }

    /// Right-handed quarter turns in `0..4`, as [`transform::state`] takes.
    #[must_use]
    pub const fn turns(self) -> u8 {
        match self.angle {
            90 => 1,
            180 => 2,
            -90 | 270 => 3,
            _ => 0,
        }
    }

    /// `StructureTransform.apply(BlockPos)`.
    #[must_use]
    pub fn apply_pos(self, local: BlockPos) -> BlockPos {
        let centered = Vector3::new(
            f64::from(local.0.x),
            f64::from(local.0.y),
            f64::from(local.0.z),
        );
        let turned = rotate_vec(centered, f64::from(self.angle), self.axis);
        BlockPos(Vector3::new(
            (turned.x + 0.5).floor() as i32 + self.offset.0.x,
            (turned.y + 0.5).floor() as i32 + self.offset.0.y,
            (turned.z + 0.5).floor() as i32 + self.offset.0.z,
        ))
    }

    /// `StructureTransform.apply(Vec3)`.
    #[must_use]
    pub fn apply_vec(self, local: Vector3<f64>) -> Vector3<f64> {
        let half = Vector3::new(0.5, 0.5, 0.5);
        let turned = rotate_vec(local - half, f64::from(self.angle), self.axis) + half;
        Vector3::new(
            turned.x + f64::from(self.offset.0.x),
            turned.y + f64::from(self.offset.0.y),
            turned.z + f64::from(self.offset.0.z),
        )
    }

    /// `StructureTransform.STREAM_CODEC`.
    fn encode(self, out: &mut Vec<u8>) -> bool {
        let axis_ordinal = match self.axis {
            Axis::X => 0,
            Axis::Y => 1,
            Axis::Z => 2,
        };
        let rotation_ordinal = match self.rotation {
            Rotation::None => 0,
            Rotation::Clockwise90 => 1,
            Rotation::Rotate180 => 2,
            Rotation::CounterClockwise90 => 3,
        };
        out.write_i64(self.offset.as_long()).is_ok()
            && out.write_i32(self.angle).is_ok()
            && out.write_bool(true).is_ok()
            && out.write_var_int(&VarInt(axis_ordinal)).is_ok()
            && out.write_bool(true).is_ok()
            && out.write_var_int(&VarInt(rotation_ordinal)).is_ok()
            && out.write_bool(true).is_ok()
            && out.write_var_int(&VarInt(0)).is_ok() // Mirror::NONE
    }
}

struct ContraptionData {
    controller_pos: BlockPos,
    anchor: BlockPos,
    facing: BlockDirection,
    rotation_axis: Axis,
    angle: f32,
    prev_angle: f32,
    angle_delta: f32,
    stalled: bool,
    disassembled: bool,
    blocks: Vec<ContraptionBlock>,
    actors: Vec<ActorState>,
    seats: Vec<BlockPos>,
    glue: Vec<[f64; 6]>,
    bounds: [f32; 6],
    sail_blocks: i32,
}

/// Create's `ControlledContraptionEntity` for a bearing.
pub struct ControlledContraptionEntity {
    entity: Entity,
    data: Mutex<ContraptionData>,
}

impl ControlledContraptionEntity {
    /// Gathers the blocks and glue from `world`, removes them cleanly, and
    /// spawns a `create:stationary_contraption` entity at `anchor`.
    pub fn assemble(
        world: &Arc<World>,
        controller_pos: BlockPos,
        anchor: BlockPos,
        facing: BlockDirection,
        gathered: &Gathered,
    ) -> Option<Arc<Self>> {
        let entity_type = EntityType::from_name(CONTRAPTION_ENTITY)?;
        let axis = facing.to_axis();

        let mut blocks = Vec::with_capacity(gathered.blocks.len());
        let mut actors = Vec::new();
        let mut sail_blocks = 0;
        let mut seen = FxHashSet::default();
        for &world_pos in &gathered.blocks {
            let pos = BlockPos(world_pos);
            let local = BlockPos(world_pos - anchor.0);
            if !seen.insert(local) {
                continue;
            }
            let (block, state) = world.get_block_and_state(&pos);
            if mods::block_has_tag(block, "create:windmill_sails") {
                sail_blocks += 1;
            }
            let (nbt, update_tag) = world.get_block_entity(&pos).map_or((None, None), |be| {
                let mut full = NbtCompound::new();
                be.write_internal(&mut full);
                full.child_tags
                    .retain(|k, _| !matches!(&**k, "x" | "y" | "z"));
                let update = be.chunk_data_nbt();
                (Some(full), update)
            });
            if let Some(kind) = ActorKind::from_block(block) {
                actors.push(ActorState::new(local, state.id, kind));
            }
            blocks.push(ContraptionBlock {
                local_pos: local,
                state_id: state.id,
                nbt,
                update_tag,
            });
        }
        if blocks.is_empty() {
            return None;
        }

        let seats: Vec<BlockPos> = gathered
            .seats
            .iter()
            .map(|&pos| BlockPos(pos - anchor.0))
            .collect();

        let glue = take_super_glue(world, &gathered.glue, anchor);
        remove_blocks_from_world(world, &blocks, anchor);

        let bounds = expand_bounds_around_axis(&blocks, axis);
        let pos = Vector3::new(
            f64::from(anchor.0.x),
            f64::from(anchor.0.y),
            f64::from(anchor.0.z),
        );
        let entity = Entity::new(Arc::clone(world), pos, entity_type);
        entity
            .no_physics
            .store(true, std::sync::atomic::Ordering::Relaxed);
        entity
            .invulnerable
            .store(true, std::sync::atomic::Ordering::Relaxed);

        let contraption = Arc::new(Self {
            entity,
            data: Mutex::new(ContraptionData {
                controller_pos,
                anchor,
                facing,
                rotation_axis: axis,
                angle: 0.0,
                prev_angle: 0.0,
                angle_delta: 0.0,
                stalled: false,
                disassembled: false,
                blocks,
                actors,
                seats,
                glue,
                bounds,
                sail_blocks,
            }),
        });
        world.spawn_entity(contraption.clone());
        Some(contraption)
    }

    /// Entity id.
    #[must_use]
    pub const fn id(&self) -> i32 {
        self.entity.entity_id
    }

    /// Whether any actor currently holds this contraption stalled.
    #[must_use]
    pub fn is_stalled(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stalled
    }

    /// Current rotation angle in degrees.
    #[must_use]
    pub fn angle(&self) -> f32 {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .angle
    }

    /// `ControlledContraptionEntity.setAngle`.
    pub fn set_angle(&self, angle: f32) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .angle = angle;
    }

    /// `ControlledContraptionEntity.setRotationAxis`.
    pub fn set_rotation_axis(&self, axis: Axis) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rotation_axis = axis;
    }

    /// `Contraption.stop`: cancels any in-flight actor breaking animations and
    /// resets actor motion.
    pub fn stop(&self, world: &Arc<World>) {
        let mut data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cancel_all_actors(world, &mut data.actors);
        data.stalled = false;
    }

    /// `AbstractContraptionEntity.disassemble`: snaps the contraption to the
    /// nearest quarter turn, places all blocks and glue back into `world`,
    /// notifies tracking clients, and removes the entity immediately.
    pub fn disassemble(&self, world: &Arc<World>) {
        let (transform, blocks, glue) = {
            let mut data = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if data.disassembled {
                return;
            }
            data.disassembled = true;
            cancel_all_actors(world, &mut data.actors);
            data.stalled = false;
            let transform =
                StructureTransform::from_angle(data.anchor, data.rotation_axis, data.angle);
            let blocks = std::mem::take(&mut data.blocks);
            let glue = std::mem::take(&mut data.glue);
            (transform, blocks, glue)
        };

        self.send_disassembly_packet(world, transform);
        place_blocks_into_world(world, &blocks, transform);
        restore_glue(world, &glue, transform);
        world.remove_entity(self);
    }

    fn send_disassembly_packet(&self, world: &World, transform: StructureTransform) {
        let mut buf = Vec::with_capacity(32);
        if buf.write_i32(self.entity.entity_id).is_err() || !transform.encode(&mut buf) {
            return;
        }
        let packet = CCustomPayload::new(CONTRAPTION_DISASSEMBLE, &buf);
        if let Some(tracked) = world
            .entity_tracker
            .get_tracked_entity(self.entity.entity_id)
        {
            tracked.send_to_tracking_players(&packet, world);
        }
    }

    fn send_stall_packet(&self, world: &World, angle: f32) {
        let pos = self.entity.pos.load();
        let mut buf = Vec::with_capacity(32);
        if buf.write_i32(self.entity.entity_id).is_err()
            || buf.write_f64(pos.x).is_err()
            || buf.write_f64(pos.y).is_err()
            || buf.write_f64(pos.z).is_err()
            || buf.write_f32(angle).is_err()
        {
            return;
        }
        let packet = CCustomPayload::new(CONTRAPTION_STALL, &buf);
        if let Some(tracked) = world
            .entity_tracker
            .get_tracked_entity(self.entity.entity_id)
        {
            tracked.send_to_tracking_players(&packet, world);
        }
    }

    /// `AbstractContraptionEntity.tickActors` + `ControlledContraptionEntity.shouldActorTrigger`.
    fn tick_actors(&self, world: &Arc<World>) {
        let (stalled_before, stalled_now, angle, controller_pos) = {
            let mut data = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if data.disassembled {
                return;
            }
            data.angle_delta = data.angle - data.prev_angle;
            data.prev_angle = data.angle;
            let stalled_before = data.stalled;
            let anchor = data.anchor;
            let angle = data.angle;
            let angle_delta = data.angle_delta;
            let axis = data.rotation_axis;
            let facing = data.facing;

            let mut any_stalled = false;
            for actor in &mut data.actors {
                tick_one_actor(world, actor, anchor, angle, angle_delta, axis, facing);
                any_stalled |= actor.stall;
            }
            data.stalled = any_stalled;
            (stalled_before, any_stalled, angle, data.controller_pos)
        };

        if !stalled_before && stalled_now {
            self.send_stall_packet(world, angle);
            if let Some(be) = world.get_block_entity(&controller_pos)
                && let Some(bearing) = be
                    .as_any()
                    .downcast_ref::<super::bearing::MechanicalBearingBlockEntity>()
            {
                bearing.on_stall(world);
            }
        }
        if stalled_now != stalled_before {
            self.entity
                .send_meta_data(&[Metadata::new(DATA_STALLED, stalled_now)], None);
        }
    }

    /// Builds the spawn NBT read by `ControlledContraptionEntity.readSpawnData`.
    fn build_spawn_nbt(&self) -> NbtCompound {
        let data = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut root = NbtCompound::new();
        let rel = data.controller_pos.0 - data.anchor.0;
        root.put(
            "ControllerRelative",
            NbtTag::IntArray(vec![rel.x, rel.y, rel.z]),
        );
        root.put_string("Axis", axis_enum_name(data.rotation_axis).to_owned());
        root.put_float("Angle", data.angle);
        root.put_bool("Stalled", data.stalled);
        root.put_bool("Initialized", true);

        let mut contraption = NbtCompound::new();
        contraption.put_string("Type", "create:bearing".to_owned());
        contraption.put_int("Sails", data.sail_blocks);
        contraption.put_int("Facing", i32::from(data.facing.to_index()));
        contraption.put(
            "Anchor",
            NbtTag::IntArray(vec![data.anchor.0.x, data.anchor.0.y, data.anchor.0.z]),
        );
        contraption.put_bool("Stalled", data.stalled);
        contraption.put_bool("BottomlessSupply", false);
        contraption.put(
            "BoundsFront",
            NbtTag::List(data.bounds.iter().map(|&v| NbtTag::Float(v)).collect()),
        );
        contraption.put_compound("Blocks", write_blocks_compound(&data.blocks));
        contraption.put("Actors", write_actors_list(&data.actors));
        contraption.put("CapturedMultiblocks", NbtTag::List(Vec::new()));
        contraption.put("DisabledActors", NbtTag::List(Vec::new()));
        contraption.put("Interactors", NbtTag::List(Vec::new()));
        contraption.put("Superglue", NbtTag::List(Vec::new()));
        contraption.put(
            "Seats",
            NbtTag::List(
                data.seats
                    .iter()
                    .map(|pos| {
                        let mut c = NbtCompound::new();
                        c.put("Pos", NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]));
                        NbtTag::Compound(c)
                    })
                    .collect(),
            ),
        );
        contraption.put("Passengers", NbtTag::List(Vec::new()));
        contraption.put("SubContraptions", NbtTag::List(Vec::new()));
        contraption.put("items", NbtTag::List(Vec::new()));
        contraption.put("fluids", NbtTag::List(Vec::new()));
        root.put_compound("Contraption", contraption);
        root
    }
}

impl EntityBase for ControlledContraptionEntity {
    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    /// `ControlledContraptionEntity.tickContraption`.
    fn tick(&self, _caller: &dyn EntityBase, _server: &Server) {
        let world = self.entity.world.load_full();
        self.tick_actors(&world);
        let (controller_pos, disassembled) = {
            let data = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (data.controller_pos, data.disassembled)
        };
        if disassembled {
            return;
        }
        // Discard if the bearing that owns us is gone (matches
        // `ControlledContraptionEntity.tickContraption`).
        if world
            .level
            .is_chunk_loaded(&controller_pos.chunk_position())
            && world
                .get_block_entity(&controller_pos)
                .and_then(|be| {
                    be.as_any()
                        .downcast_ref::<super::bearing::MechanicalBearingBlockEntity>()
                        .map(|_| ())
                })
                .is_none()
        {
            self.disassemble(&world);
        }
    }

    fn is_pushable(&self) -> bool {
        false
    }

    fn is_pushed_by_fluids(&self) -> bool {
        false
    }

    fn is_immune_to_explosion(&self) -> bool {
        true
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        _amount: f32,
        _damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        _source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        false
    }

    fn interact(
        &self,
        _player: &Arc<Player>,
        _item_stack: &mut pumpkin_data::item_stack::ItemStack,
    ) -> bool {
        false
    }

    fn neoforge_spawn_data(&self) -> Option<Vec<u8>> {
        let nbt = self.build_spawn_nbt();
        let mut payload = Vec::new();
        payload
            .write_compound_nbt_with_version(
                Some(&nbt),
                &pumpkin_util::version::JavaMinecraftVersion::V_1_21,
            )
            .ok()?;
        let mut out = Vec::with_capacity(payload.len() + 10);
        out.write_var_int(&VarInt(self.entity.entity_id)).ok()?;
        out.write_var_int(&VarInt(i32::try_from(payload.len()).ok()?))
            .ok()?;
        out.extend_from_slice(&payload);
        Some(out)
    }

    fn send_bedrock_spawn_packet(&self, _client: &BedrockClient) {}
}

fn cancel_all_actors(world: &Arc<World>, actors: &mut [ActorState]) {
    for actor in actors {
        if let Some(pos) = actor.breaking_pos.take()
            && actor.progress != 0
        {
            world.set_block_destroy_stage(actor.breaker_id, pos, -1);
        }
        actor.progress = 0;
        actor.ticks_until_next_progress = 0;
        actor.stall = false;
        actor.position = None;
        actor.motion = Vector3::new(0.0, 0.0, 0.0);
        actor.relative_motion = Vector3::new(0.0, 0.0, 0.0);
    }
}

/// `AbstractContraptionEntity.tickActors` + `BlockBreakingMovementBehaviour`
/// for one drill or saw actor.
fn tick_one_actor(
    world: &Arc<World>,
    actor: &mut ActorState,
    anchor: BlockPos,
    angle: f32,
    angle_delta: f32,
    axis: Axis,
    bearing_facing: BlockDirection,
) {
    let Some(facing) = facing_of(actor.state_id) else {
        return;
    };
    let facing_offset = facing.to_offset().to_f64();
    let active_offset = facing_offset * 0.65;
    let local_center = Vector3::new(
        f64::from(actor.local_pos.0.x) + 0.5 + active_offset.x,
        f64::from(actor.local_pos.0.y) + 0.5 + active_offset.y,
        f64::from(actor.local_pos.0.z) + 0.5 + active_offset.z,
    );
    let actor_pos = to_global_vec(anchor, f64::from(angle), axis, local_center);
    let grid_pos = block_pos_containing(actor_pos);

    // Short-circuit when stalled, matching `AbstractContraptionEntity.tickActors`:
    // `motion` and `relative_motion` keep their pre-stall values while breaking.
    let new_pos_visited = !actor.stall
        && should_actor_trigger(
            actor,
            actor_pos,
            grid_pos,
            angle,
            angle_delta,
            axis,
            bearing_facing,
            active_offset,
        );
    actor.position = Some(actor_pos);

    // `SawMovementBehaviour.isActive`: saws do not cut backwards.
    let active = match actor.kind {
        ActorKind::Drill => true,
        ActorKind::Saw => !is_vec_pointing_towards(actor.relative_motion, facing.opposite()),
    };
    if !active {
        return;
    }

    if new_pos_visited && !actor.stall {
        visit_new_position(world, actor, grid_pos, facing, angle, axis);
        actor.first_movement = false;
    }

    tick_breaker(world, actor, block_pos_containing(actor_pos));
}

#[expect(clippy::too_many_arguments)]
fn should_actor_trigger(
    actor: &mut ActorState,
    actor_pos: Vector3<f64>,
    grid_pos: BlockPos,
    angle: f32,
    angle_delta: f32,
    axis: Axis,
    bearing_facing: BlockDirection,
    active_offset: Vector3<f64>,
) -> bool {
    let Some(previous) = actor.position else {
        return false;
    };
    actor.motion = actor_pos - previous;
    actor.relative_motion = rotate_vec(actor.motion, -f64::from(angle), axis);
    if block_pos_containing(previous) != grid_pos
        || (actor.relative_motion.length_squared() > 0.0 && actor.first_movement)
    {
        return true;
    }
    // `ControlledContraptionEntity.shouldActorTrigger`: an actor right on the
    // rotation axis pointing along it still triggers periodically while turning.
    let off_axis_offset = match axis {
        Axis::X => active_offset.y != 0.0 || active_offset.z != 0.0,
        Axis::Y => active_offset.x != 0.0 || active_offset.z != 0.0,
        Axis::Z => active_offset.x != 0.0 || active_offset.y != 0.0,
    };
    let on_same_axis = match axis {
        Axis::X => actor.local_pos.0.y == 0 && actor.local_pos.0.z == 0,
        Axis::Y => actor.local_pos.0.x == 0 && actor.local_pos.0.z == 0,
        Axis::Z => actor.local_pos.0.x == 0 && actor.local_pos.0.y == 0,
    };
    if off_axis_offset || !on_same_axis {
        return false;
    }
    let scale = f64::from(angle_delta) / 360.0;
    actor.motion = bearing_facing.to_offset().to_f64() * scale;
    actor.relative_motion = actor.motion;
    if actor.stationary_timer > 0 {
        actor.stationary_timer -= 1;
        false
    } else {
        actor.stationary_timer = 20;
        true
    }
}

/// `BlockBreakingMovementBehaviour.visitNewPosition` + `SawMovementBehaviour.visitNewPosition`.
fn visit_new_position(
    world: &Arc<World>,
    actor: &mut ActorState,
    pos: BlockPos,
    facing: BlockDirection,
    angle: f32,
    axis: Axis,
) {
    let (_, state) = world.get_block_and_state(&pos);
    if !state.is_solid() {
        damage_entities(world, pos, &actor.relative_motion);
    }
    if can_break_actor(world, &pos, actor.kind).is_some() {
        actor.breaking_pos = Some(pos);
        actor.progress = 0;
        actor.ticks_until_next_progress = 0;
        actor.stall = true;
    }
    // A saw pointing vertically does not cut blocks.
    if actor.kind == ActorKind::Saw && actor.breaking_pos.is_some() {
        let rot = rotate_vec(facing.to_offset().to_f64(), f64::from(angle), axis);
        if nearest_direction(rot).to_axis() == Axis::Y {
            actor.breaking_pos = None;
            actor.stall = false;
        }
    }
}

/// `BlockBreakingMovementBehaviour.tickBreaker`.
fn tick_breaker(world: &Arc<World>, actor: &mut ActorState, tool_pos: BlockPos) {
    let Some(breaking_pos) = actor.breaking_pos else {
        actor.stall = false;
        return;
    };
    if actor.relative_motion.length_squared() == 0.0 {
        actor.stall = false;
        return;
    }
    if actor.ticks_until_next_progress > 0 {
        actor.ticks_until_next_progress -= 1;
        return;
    }
    let Some(state_id) = can_break_actor(world, &breaking_pos, actor.kind) else {
        if actor.progress != 0 {
            world.set_block_destroy_stage(actor.breaker_id, breaking_pos, -1);
        }
        actor.breaking_pos = None;
        actor.progress = 0;
        actor.stall = false;
        return;
    };
    let state = BlockState::from_id(state_id);
    let block = Block::from_state_id(state_id);
    let hardness = state.hardness;
    let break_speed = (animation_speed(&actor.motion) / 500.0).clamp(1.0 / 128.0, 16.0);
    let step = if hardness <= 0.0 {
        10
    } else {
        ((break_speed / hardness) as i32).clamp(1, 10 - actor.progress)
    };
    actor.progress = (actor.progress + step).min(10);
    let at = breaking_pos.to_centered_f64();
    world.play_sound_fine(
        breaking::hit_sound(block),
        SoundCategory::Blocks,
        &at,
        0.25,
        1.0,
    );
    if actor.progress < 10 {
        actor.ticks_until_next_progress = (hardness / break_speed) as i32;
        world.set_block_destroy_stage(actor.breaker_id, breaking_pos, actor.progress as i8);
        return;
    }
    world.set_block_destroy_stage(actor.breaker_id, breaking_pos, -1);
    actor.breaking_pos = None;
    actor.progress = 0;
    actor.stall = false;

    breaking::destroy_block_as(world, breaking_pos, 1.0, &mut |stack| {
        let mut random = rand::rng();
        let drop_pos = Vector3::new(
            at.x + random.random_range(-0.125..0.125),
            at.y + random.random_range(-0.125..0.125),
            at.z + random.random_range(-0.125..0.125),
        );
        world.drop_stack_at(drop_pos, Vector3::new(0.0, 0.0, 0.0), stack);
    });
    if actor.kind == ActorKind::Saw && !block.has_tag(&tag::Block::MINECRAFT_LEAVES) {
        saw::cut_tree(world, tool_pos, breaking_pos, state_id);
    }
}

fn can_break_actor(world: &Arc<World>, pos: &BlockPos, kind: ActorKind) -> Option<BlockStateId> {
    let (block, state) = world.get_block_and_state(pos);
    if !breaking::is_breakable(block, state) {
        return None;
    }
    match kind {
        ActorKind::Drill => {
            if state.get_block_collision_shapes().next().is_none()
                || mods::block_has_tag(block, "create:tracks")
            {
                return None;
            }
        }
        ActorKind::Saw => {
            if !saw::is_sawable(block, state) {
                return None;
            }
        }
    }
    Some(state.id)
}

/// `MovementContext.getAnimationSpeed`.
fn animation_speed(motion: &Vector3<f64>) -> f32 {
    let length = -motion.length();
    if length.abs() < 0.001_953_125 {
        return 0.0;
    }
    let scaled = (length * 1000.0 + 100.0 * length.signum()) as i32;
    ((scaled / 100) * 100).abs() as f32
}

/// `BlockBreakingMovementBehaviour.damageEntities`.
fn damage_entities(world: &Arc<World>, pos: BlockPos, relative_motion: &Vector3<f64>) {
    let damage = (6.0 * relative_motion.length().powf(0.4) + 1.0).clamp(2.0, 10.0) as f32;
    for entity in world.get_entities_at_box(&BoundingBox::from_block(&pos)) {
        if entity.get_item_entity().is_some()
            || entity.cast_any().is::<ControlledContraptionEntity>()
        {
            continue;
        }
        entity.damage(entity.as_ref(), damage, DamageType::GENERIC);
    }
}

/// `Contraption.addBlocksToWorld`.
fn place_blocks_into_world(
    world: &Arc<World>,
    blocks: &[ContraptionBlock],
    transform: StructureTransform,
) {
    let turns = transform.turns();
    for non_brittles in [true, false] {
        for entry in blocks {
            let block = Block::from_state_id(entry.state_id);
            let orig_state = BlockState::from_id(entry.state_id);
            if non_brittles == attachment::brittle(block, orig_state) {
                continue;
            }
            let target_pos = transform.apply_pos(entry.local_pos);
            let new_state_id = transform::state(block, entry.state_id, transform.axis, turns);
            let new_state = BlockState::from_id(new_state_id);
            let (_, existing_state) = world.get_block_and_state(&target_pos);
            let can_replace = existing_state.hardness != -1.0
                && (new_state.get_block_collision_shapes().next().is_some()
                    || existing_state.get_block_collision_shapes().next().is_none());
            if !can_replace {
                continue;
            }
            if !existing_state.is_air() && !existing_state.is_liquid() {
                breaking::destroy_block_as(world, target_pos, 1.0, &mut |stack| {
                    world.drop_stack_at(
                        target_pos.to_centered_f64(),
                        Vector3::new(0.0, 0.0, 0.0),
                        stack,
                    );
                });
            }
            world.set_block_state(&target_pos, new_state_id, BlockFlags::NOTIFY_ALL);
            if let Some(saved) = &entry.nbt {
                let mut nbt = saved.clone();
                nbt.put_int("x", target_pos.0.x);
                nbt.put_int("y", target_pos.0.y);
                nbt.put_int("z", target_pos.0.z);
                if let Some(restored) = block_entity_from_nbt(&nbt) {
                    world.add_block_entity(Arc::clone(&restored));
                    world.add_block_entity_nbt(target_pos, &nbt);
                    kinetics::reset(world, &target_pos);
                }
            } else {
                kinetics::reset(world, &target_pos);
            }
        }
    }
}

/// Brings super glue boxes back into the world, turned by `transform`.
fn restore_glue(world: &Arc<World>, glue: &[[f64; 6]], transform: StructureTransform) {
    for &b in glue {
        let c0 = transform.apply_vec(Vector3::new(b[0], b[1], b[2]));
        let c1 = transform.apply_vec(Vector3::new(b[3], b[4], b[5]));
        let bounds = [
            c0.x.min(c1.x).round(),
            c0.y.min(c1.y).round(),
            c0.z.min(c1.z).round(),
            c0.x.max(c1.x).round(),
            c0.y.max(c1.y).round(),
            c0.z.max(c1.z).round(),
        ];
        GlueEntity::spawn(world, GlueKind::Super, bounds);
    }
}

/// `Contraption.writeBlocksCompound` (paletted, for spawn packets).
fn write_blocks_compound(blocks: &[ContraptionBlock]) -> NbtCompound {
    let mut palette_ids: Vec<BlockStateId> = Vec::new();
    let mut palette_index: FxHashMap<BlockStateId, i32> = FxHashMap::default();
    let mut block_list = Vec::with_capacity(blocks.len());

    for entry in blocks {
        let id = *palette_index.entry(entry.state_id).or_insert_with(|| {
            let idx = palette_ids.len() as i32;
            palette_ids.push(entry.state_id);
            idx
        });
        let mut comp = NbtCompound::new();
        comp.put_long("Pos", entry.local_pos.as_long());
        comp.put_int("State", id);
        if let Some(update) = &entry.update_tag {
            comp.put_compound("Data", update.clone());
        } else if let Some(nbt) = &entry.nbt {
            comp.put_compound("Data", nbt.clone());
            comp.put_bool("Legacy", true);
        }
        block_list.push(NbtTag::Compound(comp));
    }

    let palette_nbt: Vec<NbtTag> = palette_ids.into_iter().map(block_state_to_nbt).collect();

    let mut compound = NbtCompound::new();
    compound.put("Palette", NbtTag::List(palette_nbt));
    compound.put("BlockList", NbtTag::List(block_list));
    compound
}

/// `NbtUtils.writeBlockState`.
fn block_state_to_nbt(id: BlockStateId) -> NbtTag {
    let block = Block::from_state_id(id);
    let mut comp = NbtCompound::new();
    let name = if block.name.contains(':') {
        block.name.to_owned()
    } else {
        format!("minecraft:{}", block.name)
    };
    comp.put_string("Name", name);
    let modded = mods::state_props(id);
    let vanilla = block
        .properties(id)
        .map_or_else(Vec::new, |props| props.to_props());
    let props: Vec<(&str, &str)> = if modded.is_empty() {
        vanilla.iter().map(|(k, v)| (*k, *v)).collect()
    } else {
        modded.to_vec()
    };
    if !props.is_empty() {
        let mut props_comp = NbtCompound::new();
        for (k, v) in props {
            props_comp.put_string(k, v.to_owned());
        }
        comp.put_compound("Properties", props_comp);
    }
    NbtTag::Compound(comp)
}

/// `Contraption.writeNBT`'s `Actors` list.
fn write_actors_list(actors: &[ActorState]) -> NbtTag {
    NbtTag::List(
        actors
            .iter()
            .map(|actor| {
                let mut comp = NbtCompound::new();
                comp.put(
                    "Pos",
                    NbtTag::IntArray(vec![
                        actor.local_pos.0.x,
                        actor.local_pos.0.y,
                        actor.local_pos.0.z,
                    ]),
                );
                comp.put("Motion", vec3_nbt(actor.motion));
                comp.put("RelativeMotion", vec3_nbt(actor.relative_motion));
                if let Some(pos) = actor.position {
                    comp.put("Position", vec3_nbt(pos));
                }
                comp.put_bool("Stall", actor.stall);
                comp.put_bool("FirstMovement", actor.first_movement);
                comp.put_compound("Data", NbtCompound::new());
                NbtTag::Compound(comp)
            })
            .collect(),
    )
}

fn vec3_nbt(v: Vector3<f64>) -> NbtTag {
    NbtTag::List(vec![
        NbtTag::Double(v.x),
        NbtTag::Double(v.y),
        NbtTag::Double(v.z),
    ])
}

/// `Contraption.removeBlocksFromWorld`: captures super glue relative to
/// `anchor` and removes the world's glue entities.
fn take_super_glue(world: &World, glue_ids: &[i32], anchor: BlockPos) -> Vec<[f64; 6]> {
    let mut glue = Vec::new();
    let ax = f64::from(anchor.0.x);
    let ay = f64::from(anchor.0.y);
    let az = f64::from(anchor.0.z);
    for &glue_id in glue_ids {
        if let Some(b) = with_glue_by_id(world, glue_id, GlueEntity::bounds) {
            glue.push([
                b[0] - ax,
                b[1] - ay,
                b[2] - az,
                b[3] - ax,
                b[4] - ay,
                b[5] - az,
            ]);
        }
        if let Some(entity) = world.get_entity_by_id(glue_id) {
            world.remove_entity(entity.as_ref());
        }
    }
    glue
}

/// `Contraption.removeBlocksFromWorld`: brittles first so they do not pop off
/// while their support is cleared, preserving waterlogged water.
fn remove_blocks_from_world(world: &Arc<World>, blocks: &[ContraptionBlock], anchor: BlockPos) {
    let remove_flags =
        BlockFlags::NOTIFY_LISTENERS | BlockFlags::FORCE_STATE | BlockFlags::SKIP_DROPS;
    for brittles in [true, false] {
        for entry in blocks {
            let block = Block::from_state_id(entry.state_id);
            let state = BlockState::from_id(entry.state_id);
            if attachment::brittle(block, state) != brittles {
                continue;
            }
            let world_pos = BlockPos(entry.local_pos.0 + anchor.0);
            world.remove_block_entity(&world_pos);
            let replacement = if is_waterlogged(block, entry.state_id) {
                Block::WATER.default_state.id
            } else {
                Block::AIR.default_state.id
            };
            world.set_block_state(&world_pos, replacement, remove_flags);
        }
    }
}

/// `Contraption.expandBoundsAroundAxis`.
fn expand_bounds_around_axis(blocks: &[ContraptionBlock], axis: Axis) -> [f32; 6] {
    let (mut min_x, mut min_y, mut min_z) = (0i32, 0i32, 0i32);
    let (mut max_x, mut max_y, mut max_z) = (1i32, 1i32, 1i32);
    let mut max_dist_sq = 0i32;
    for entry in blocks {
        let p = entry.local_pos.0;
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        min_z = min_z.min(p.z);
        max_x = max_x.max(p.x + 1);
        max_y = max_y.max(p.y + 1);
        max_z = max_z.max(p.z + 1);
        let (a, b) = match axis {
            Axis::X => (p.y, p.z),
            Axis::Y => (p.x, p.z),
            Axis::Z => (p.x, p.y),
        };
        max_dist_sq = max_dist_sq.max(a * a + b * b);
    }
    let radius = (f64::from(max_dist_sq).sqrt().ceil()) as i32;
    let mut lo = [-radius - 1; 3];
    let mut hi = [radius + 2; 3];
    match axis {
        Axis::X => {
            lo[0] = min_x;
            hi[0] = max_x;
        }
        Axis::Y => {
            lo[1] = min_y;
            hi[1] = max_y;
        }
        Axis::Z => {
            lo[2] = min_z;
            hi[2] = max_z;
        }
    }
    [
        lo[0] as f32,
        lo[1] as f32,
        lo[2] as f32,
        hi[0] as f32,
        hi[1] as f32,
        hi[2] as f32,
    ]
}

fn is_waterlogged(block: &Block, state_id: BlockStateId) -> bool {
    if mods::state_prop(state_id, "waterlogged") == Some("true") {
        return true;
    }
    block.properties(state_id).is_some_and(|props| {
        props
            .to_props()
            .iter()
            .any(|(k, v)| *k == "waterlogged" && *v == "true")
    })
}

const fn axis_enum_name(axis: Axis) -> &'static str {
    match axis {
        Axis::X => "X",
        Axis::Y => "Y",
        Axis::Z => "Z",
    }
}

/// `AbstractContraptionEntity.toGlobalVector`.
fn to_global_vec(
    anchor: BlockPos,
    angle_deg: f64,
    axis: Axis,
    local: Vector3<f64>,
) -> Vector3<f64> {
    let half = Vector3::new(0.5, 0.5, 0.5);
    let turned = rotate_vec(local - half, angle_deg, axis) + half;
    Vector3::new(
        turned.x + f64::from(anchor.0.x),
        turned.y + f64::from(anchor.0.y),
        turned.z + f64::from(anchor.0.z),
    )
}

/// `VecHelper.rotate(Vec3, double deg, Axis)`.
#[must_use]
pub fn rotate_vec(v: Vector3<f64>, deg: f64, axis: Axis) -> Vector3<f64> {
    if deg == 0.0 {
        return v;
    }
    let rad = deg.to_radians();
    let sin = rad.sin();
    let cos = rad.cos();
    match axis {
        Axis::X => Vector3::new(v.x, v.y * cos - v.z * sin, v.z * cos + v.y * sin),
        Axis::Y => Vector3::new(v.x * cos + v.z * sin, v.y, v.z * cos - v.x * sin),
        Axis::Z => Vector3::new(v.x * cos - v.y * sin, v.y * cos + v.x * sin, v.z),
    }
}

/// `VecHelper.isVecPointingTowards(Vec3, Direction)`.
fn is_vec_pointing_towards(v: Vector3<f64>, dir: BlockDirection) -> bool {
    let len_sq = v.length_squared();
    if len_sq == 0.0 {
        return false;
    }
    let d = dir.to_offset().to_f64();
    (v.x * d.x + v.y * d.y + v.z * d.z) / len_sq.sqrt() > 0.125
}

/// `Direction.getNearest(double, double, double)`.
fn nearest_direction(v: Vector3<f64>) -> BlockDirection {
    let mut best = BlockDirection::North;
    let mut best_dot = f64::MIN;
    for dir in BlockDirection::all() {
        let d = dir.to_offset().to_f64();
        let dot = v.x * d.x + v.y * d.y + v.z * d.z;
        if dot > best_dot {
            best_dot = dot;
            best = dir;
        }
    }
    best
}

const fn block_pos_containing(v: Vector3<f64>) -> BlockPos {
    BlockPos(Vector3::new(
        v.x.floor() as i32,
        v.y.floor() as i32,
        v.z.floor() as i32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structure_transform_rotates_arm_around_z_like_create() {
        let anchor = BlockPos(Vector3::new(-50, 150, -319));
        let t = StructureTransform::from_angle(anchor, Axis::Z, 90.0);
        assert_eq!(t.angle, 90);
        assert_eq!(t.rotation, Rotation::CounterClockwise90);
        assert_eq!(t.turns(), 1);
        assert_eq!(
            t.apply_pos(BlockPos(Vector3::new(2, 0, 0))),
            BlockPos(Vector3::new(-50, 152, -319))
        );
        assert_eq!(
            t.apply_pos(BlockPos(Vector3::new(-2, 0, 0))),
            BlockPos(Vector3::new(-50, 148, -319))
        );
    }

    #[test]
    fn structure_transform_snaps_negative_quarter_turn() {
        let anchor = BlockPos(Vector3::new(0, 64, 0));
        let t = StructureTransform::from_angle(anchor, Axis::Y, -85.0);
        assert_eq!(t.angle, -90);
        assert_eq!(t.rotation, Rotation::Clockwise90);
        assert_eq!(t.turns(), 3);
        assert_eq!(
            t.apply_pos(BlockPos(Vector3::new(0, 0, 2))),
            BlockPos(Vector3::new(-2, 64, 0))
        );
    }
}
