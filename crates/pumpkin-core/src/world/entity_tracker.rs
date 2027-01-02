use std::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{self, Relaxed},
};
use std::sync::{Arc, RwLock};

use bytes::BufMut;
use crossbeam::atomic::AtomicCell;
use dashmap::DashMap;
use pumpkin_data::entity::EntityType;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_protocol::ClientPacket;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{
    CEntityVelocity, CHeadRot, CRemoveEntities, CSetEntityMetadata, CSetEquipment, CSetPassengers,
    CTeleportEntity, CUpdateEntityPos, CUpdateEntityPosRot, CUpdateEntityRot, Metadata,
};
use pumpkin_util::GameMode;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::{get_section_cord, pack_degrees};
use pumpkin_world::cylindrical_chunk_iterator::Cylindrical;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::net::ClientPlatform;
use crate::net::java::JavaClient;
use crate::world::World;
use crate::world::chunker::get_view_distance;

/// Vanilla `VecDeltaCodec.encode`: Java `Math.round` on the 1/4096
pub(crate) fn encode_pos(value: f64) -> i64 {
    (value * 4096.0 + 0.5).floor() as i64
}

/// Whether `player`'s client negotiated the Sable sub-level channel.
pub(crate) fn viewer_has_sable(player: &Player) -> bool {
    let ClientPlatform::Java(client) = player.client.as_ref();
    client.has_mod_channel(crate::world::sublevel::sable::DETECT_CHANNEL)
}

/// Vanilla `ServerEntity.sendChanges` packet choice.
#[derive(Clone, Copy)]
enum MoveSync {
    Pos(Vector3<i16>),
    Rot,
    PosRot(Vector3<i16>),
    Absolute,
}

impl MoveSync {
    const fn sends_position(self) -> bool {
        !matches!(self, Self::Rot)
    }

    const fn sends_rotation(self) -> bool {
        !matches!(self, Self::Pos(_))
    }
}

#[derive(Clone, Copy)]
struct PlayerViewSnapshot<'a> {
    player: &'a Arc<Player>,
    entity_id: i32,
    pos: Vector3<f64>,
    watched: Cylindrical,
    view_distance: i32,
}

pub struct TrackedEntity {
    pub entity: Arc<dyn EntityBase>,
    pub entity_id: i32,
    pub tracking_range: u32,
    pub update_interval: u32,
    pub track_deltas: bool,
    seen_by: RwLock<FxHashMap<Uuid, Arc<Player>>>,
    pub last_section_pos: AtomicCell<Vector3<i32>>,
    pos_dirty: AtomicBool,
    tick_count: AtomicU32,
    teleport_delay: AtomicU32,
    was_on_ground: AtomicBool,
    was_riding: AtomicBool,
    /// Where the next position packet sends the entity, ahead of where it
    /// stands: what carried it this tick (see [`Self::set_sync_lead`]).
    sync_lead: AtomicCell<Vector3<f64>>,
}

impl TrackedEntity {
    #[must_use]
    pub fn new(
        entity: Arc<dyn EntityBase>,
        range: u32,
        update_interval: u32,
        track_deltas: bool,
    ) -> Self {
        let base = entity.get_entity();
        let entity_id = base.entity_id;
        let pos = base.pos.load();
        let on_ground = base.on_ground.load(Relaxed);
        let rot = [
            pack_degrees(base.pitch.load()),
            pack_degrees(base.yaw.load()),
            pack_degrees(base.head_yaw.load()),
        ];
        // Vanilla `ServerEntity` ctor: sync state starts at the current values.
        base.last_sent_pos.store(pos);
        base.last_sent_velocity.store(base.velocity.load());
        base.last_sent_pitch.store(rot[0], Relaxed);
        base.last_sent_yaw.store(rot[1], Relaxed);
        base.last_sent_head_yaw.store(rot[2], Relaxed);
        let last_section_pos = Vector3::new(
            get_section_cord(pos.x.floor() as i32),
            get_section_cord(pos.y.floor() as i32),
            get_section_cord(pos.z.floor() as i32),
        );
        Self {
            entity,
            entity_id,
            tracking_range: range,
            update_interval,
            track_deltas,
            seen_by: RwLock::default(),
            last_section_pos: AtomicCell::new(last_section_pos),
            pos_dirty: AtomicBool::new(false),
            tick_count: AtomicU32::new(0),
            teleport_delay: AtomicU32::new(0),
            was_on_ground: AtomicBool::new(on_ground),
            was_riding: AtomicBool::new(false),
            sync_lead: AtomicCell::new(Vector3::default()),
        }
    }

    /// What carried the entity this tick says where its next position packet
    /// sends it. Clients lerp a mob over three ticks, so an entity moving with
    /// something else is sent ahead of where it stands.
    pub fn set_sync_lead(&self, lead: Vector3<f64>) {
        self.sync_lead.store(lead);
    }

    #[must_use]
    pub fn has_viewers(&self) -> bool {
        !self
            .seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    #[must_use]
    pub fn is_seen_by(&self, uuid: &Uuid) -> bool {
        self.seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(uuid)
    }

    /// Vanilla `ServerEntity.sendChanges`. Non-player entities only.
    pub fn send_changes(&self, world: &World) {
        let entity = self.entity.get_entity();
        if world.is_parked_in_sublevel(entity) {
            // Sable clients read one extra boolean on the position packets of
            // entities that live in a sub-level.
            crate::world::sublevel::with_parked_entity(|| self.send_changes_inner(world));
        } else {
            self.send_changes_inner(world);
        }
    }

    fn send_changes_inner(&self, world: &World) {
        if !self.has_viewers() {
            return;
        }
        let entity = self.entity.get_entity();
        let tick = self.tick_count.fetch_add(1, Relaxed);
        let needs_sync = entity.velocity_dirty.swap(false, Ordering::SeqCst);
        // Head yaw stays live every tick, only position/rotation sync is throttled.
        if tick.is_multiple_of(self.update_interval.max(1))
            || needs_sync
            || entity.synched_data.is_dirty()
        {
            let yaw = pack_degrees(entity.yaw.load());
            let pitch = pack_degrees(entity.pitch.load());
            let rot_changed = yaw != entity.last_sent_yaw.load(Relaxed)
                || pitch != entity.last_sent_pitch.load(Relaxed);

            if self.entity.is_passenger() {
                if rot_changed {
                    self.send_move(entity, MoveSync::Rot, entity.pos.load(), yaw, pitch, world);
                    entity.last_sent_yaw.store(yaw, Relaxed);
                    entity.last_sent_pitch.store(pitch, Relaxed);
                }
                entity.last_sent_pos.store(entity.pos.load());
                entity.send_dirty_entity_data();
                self.was_riding.store(true, Relaxed);
            } else {
                let world_pos = entity
                    .pos
                    .load()
                    .add(&self.sync_lead.swap(Vector3::default()));
                let carried_wire_pos = if crate::world::sublevel::sending_parked_entity() {
                    None
                } else {
                    world.carried_entity_wire_position(entity.entity_id, world_pos)
                };
                let wire_pos = carried_wire_pos.unwrap_or(world_pos);
                let sync = self.pick_move(entity, wire_pos, tick, rot_changed);
                if needs_sync || self.track_deltas || entity.is_fall_flying() {
                    self.send_motion(entity, world);
                }
                if let Some(sync) = sync {
                    if carried_wire_pos.is_some() {
                        self.send_move_for_carried(
                            entity, sync, wire_pos, world_pos, yaw, pitch, world,
                        );
                    } else {
                        self.send_move(entity, sync, wire_pos, yaw, pitch, world);
                    }
                }
                entity.send_dirty_entity_data();
                if let Some(sync) = sync {
                    if sync.sends_position() {
                        entity.last_sent_pos.store(wire_pos);
                    }
                    if sync.sends_rotation() {
                        entity.last_sent_yaw.store(yaw, Relaxed);
                        entity.last_sent_pitch.store(pitch, Relaxed);
                    }
                }
                self.was_riding.store(false, Relaxed);
            }
        }

        // Java `CHeadRot` is per-tick. Bedrock watchers of this entity get head yaw from
        // `send_bedrock_move` (`MoveActorDelta` HAS_HEAD_YAW), not from this packet.
        let head_yaw = pack_degrees(entity.head_yaw.load());
        if head_yaw != entity.last_sent_head_yaw.load(Relaxed) {
            self.send_to_tracking_players(&CHeadRot::new(VarInt(self.entity_id), head_yaw), world);
            entity.last_sent_head_yaw.store(head_yaw, Relaxed);
        }
    }

    fn pick_move(
        &self,
        entity: &Entity,
        pos: Vector3<f64>,
        tick: u32,
        rot_changed: bool,
    ) -> Option<MoveSync> {
        let teleport_delay = self.teleport_delay.fetch_add(1, Relaxed) + 1;
        let base = entity.last_sent_pos.load();
        let send_pos = (pos - base).length_squared() >= f64::from(7.629_394_5e-6f32)
            || tick.is_multiple_of(60);
        let delta = match (
            i16::try_from(encode_pos(pos.x) - encode_pos(base.x)),
            i16::try_from(encode_pos(pos.y) - encode_pos(base.y)),
            i16::try_from(encode_pos(pos.z) - encode_pos(base.z)),
        ) {
            (Ok(x), Ok(y), Ok(z)) => Some(Vector3::new(x, y, z)),
            _ => None,
        };
        let on_ground = entity.on_ground.load(Relaxed);
        let is_arrow = [
            &EntityType::ARROW,
            &EntityType::SPECTRAL_ARROW,
            &EntityType::TRIDENT,
        ]
        .contains(&entity.entity_type);

        match delta {
            Some(delta)
                if teleport_delay <= 400
                    && !self.was_riding.load(Relaxed)
                    && self.was_on_ground.load(Relaxed) == on_ground =>
            {
                if (send_pos && rot_changed) || is_arrow {
                    Some(MoveSync::PosRot(delta))
                } else if send_pos {
                    Some(MoveSync::Pos(delta))
                } else if rot_changed {
                    Some(MoveSync::Rot)
                } else {
                    None
                }
            }
            _ => {
                self.was_on_ground.store(on_ground, Relaxed);
                self.teleport_delay.store(0, Relaxed);
                Some(MoveSync::Absolute)
            }
        }
    }

    fn send_motion(&self, entity: &Entity, world: &World) {
        let velocity = entity.velocity.load();
        let diff = (velocity - entity.last_sent_velocity.load()).length_squared();
        if diff > 1.0e-7 || (diff > 0.0 && velocity.length_squared() == 0.0) {
            entity.last_sent_velocity.store(velocity);
            self.send_to_tracking_players(
                &CEntityVelocity::new(VarInt(self.entity_id), velocity),
                world,
            );
        }
    }

    /// `pos` is where the entity is sent, lead included.
    fn send_move(
        &self,
        entity: &Entity,
        sync: MoveSync,
        pos: Vector3<f64>,
        yaw: u8,
        pitch: u8,
        world: &World,
    ) {
        let on_ground = entity.on_ground.load(Relaxed);
        let id = VarInt(self.entity_id);
        match sync {
            MoveSync::Pos(delta) => {
                self.send_to_tracking_players(&CUpdateEntityPos::new(id, delta, on_ground), world);
            }
            MoveSync::Rot => {
                self.send_to_tracking_players(
                    &CUpdateEntityRot::new(id, yaw, pitch, on_ground),
                    world,
                );
            }
            MoveSync::PosRot(delta) => self.send_to_tracking_players(
                &CUpdateEntityPosRot::new(id, delta, yaw, pitch, on_ground),
                world,
            ),
            MoveSync::Absolute => self.send_to_tracking_players(
                &CTeleportEntity::new(
                    id,
                    pos,
                    Vector3::new(0.0, 0.0, 0.0),
                    entity.yaw.load(),
                    entity.pitch.load(),
                    &[],
                    on_ground,
                ),
                world,
            ),
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn send_move_for_carried(
        &self,
        entity: &Entity,
        sync: MoveSync,
        wire_pos: Vector3<f64>,
        world_pos: Vector3<f64>,
        yaw: u8,
        pitch: u8,
        world: &World,
    ) {
        let on_ground = entity.on_ground.load(Relaxed);
        let id = VarInt(self.entity_id);
        match sync {
            MoveSync::Pos(delta) => {
                self.send_to_tracking_players_filtered(
                    &CUpdateEntityPos::new(id, delta, on_ground),
                    world,
                    viewer_has_sable,
                );
            }
            MoveSync::Rot => {
                self.send_to_tracking_players(
                    &CUpdateEntityRot::new(id, yaw, pitch, on_ground),
                    world,
                );
                return;
            }
            MoveSync::PosRot(delta) => {
                self.send_to_tracking_players_filtered(
                    &CUpdateEntityPosRot::new(id, delta, yaw, pitch, on_ground),
                    world,
                    viewer_has_sable,
                );
            }
            MoveSync::Absolute => {
                self.send_to_tracking_players_filtered(
                    &CTeleportEntity::new(
                        id,
                        wire_pos,
                        Vector3::new(0.0, 0.0, 0.0),
                        entity.yaw.load(),
                        entity.pitch.load(),
                        &[],
                        on_ground,
                    ),
                    world,
                    viewer_has_sable,
                );
            }
        }
        self.send_to_tracking_players_filtered(
            &CTeleportEntity::new(
                id,
                world_pos,
                Vector3::new(0.0, 0.0, 0.0),
                entity.yaw.load(),
                entity.pitch.load(),
                &[],
                on_ground,
            ),
            world,
            |viewer| !viewer_has_sable(viewer),
        );
    }

    fn collect_indirect_passengers(
        entity: &Arc<dyn EntityBase>,
        result: &mut Vec<Arc<dyn EntityBase>>,
    ) {
        if let Ok(passengers) = entity.get_entity().passengers.try_lock() {
            for passenger in passengers.iter() {
                result.push(passenger.clone());
                Self::collect_indirect_passengers(passenger, result);
            }
        }
    }

    #[must_use]
    pub fn get_effective_range(&self) -> u32 {
        let mut effective_range = self.tracking_range;
        let mut passengers = Vec::new();
        Self::collect_indirect_passengers(&self.entity, &mut passengers);
        for passenger in passengers {
            let passenger_range = passenger.get_entity().entity_type.client_tracking_range;
            if passenger_range > effective_range {
                effective_range = passenger_range;
            }
        }
        effective_range
    }

    fn broadcast_to_player(&self, player: &Player) -> bool {
        self.entity.get_player().is_none_or(|target_player| {
            player.gamemode.load() == GameMode::Spectator
                || target_player.gamemode.load() != GameMode::Spectator
        })
    }

    /// Starts sending the entity to `player` if that is not already happening.
    /// Returns `true` if `player` was newly paired.
    fn pair(&self, player: &Arc<Player>, world: &World) -> bool {
        if self
            .seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&player.gameprofile.id)
        {
            return false;
        }
        let inserted = self
            .seen_by
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(player.gameprofile.id, player.clone())
            .is_none();
        if inserted {
            self.add_pairing(player, world);
        }
        inserted
    }

    /// Pairs a player tracking a sub-level plot containing this entity.
    fn try_pair_sublevel(
        &self,
        player: &Arc<Player>,
        entity_chunk: Vector2<i32>,
        world: &World,
    ) -> bool {
        if !world.player_tracks_sublevel_chunk(player.gameprofile.id, entity_chunk) {
            return false;
        }
        if !self.broadcast_to_player(player) {
            self.remove_player(player);
            return true;
        }
        // Entities parked in a sub-level's plot are shown to the players
        // tracking that sub-level regardless of distance: the client relocates
        // them by the sub-level's pose, and the sub-level streams their chunk.
        // `enqueue_entity_spawn` bundles the plot-flagged teleport with the
        // spawn and NeoForge spawn data so Sable relocates the entity before
        // Flywheel builds its visual.
        crate::world::sublevel::with_parked_entity(|| {
            let _ = self.pair(player, world);
        });
        true
    }

    pub fn update_player(&self, player: &Arc<Player>, world: &World) {
        if player.get_entity().entity_id == self.entity_id {
            return;
        }
        let entity_chunk = self.entity.get_entity().chunk_pos.load();
        if self.try_pair_sublevel(player, entity_chunk, world) {
            return;
        }
        if !player
            .watched_section
            .load()
            .is_within_distance(entity_chunk.x, entity_chunk.y)
        {
            self.remove_player(player);
            return;
        }
        let player_pos = player.get_entity().pos.load();
        let player_vd = get_view_distance(player).get() as i32;
        let entity_pos = self.entity.get_entity().pos.load();
        self.update_player_in_view(
            player,
            player_pos,
            player_vd,
            entity_chunk,
            entity_pos,
            self.get_effective_range(),
            true,
            world,
        );
    }

    #[expect(clippy::too_many_arguments)]
    fn update_player_in_view(
        &self,
        player: &Arc<Player>,
        player_pos: Vector3<f64>,
        player_vd: i32,
        entity_chunk: Vector2<i32>,
        entity_pos: Vector3<f64>,
        effective_range: u32,
        chunk_changed: bool,
        world: &World,
    ) {
        let dx = player_pos.x - entity_pos.x;
        let dz = player_pos.z - entity_pos.z;
        let dist_sq = dx.mul_add(dx, dz * dz);

        let visible_range_blocks = f64::from((effective_range as i32).min(player_vd) * 16);
        let range_sq = visible_range_blocks * visible_range_blocks;

        if dist_sq <= range_sq && self.broadcast_to_player(player) {
            if !chunk_changed && self.is_seen_by(&player.gameprofile.id) {
                return;
            }
            // Vanilla `isChunkTracked`: never spawn before the chunk packet.
            if player
                .chunk_sender
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_chunk_ready(&entity_chunk)
            {
                self.pair(player, world);
                return;
            }
        }
        self.remove_player(player);
    }

    pub fn update_players(&self, players: &[Arc<Player>], world: &World) {
        if players.is_empty() {
            return;
        }
        let entity_chunk = self.entity.get_entity().chunk_pos.load();
        let mut lazy_state: Option<(Vector3<f64>, u32)> = None;
        for player in players {
            let player_entity = player.get_entity();
            if player_entity.entity_id == self.entity_id {
                continue;
            }
            if self.try_pair_sublevel(player, entity_chunk, world) {
                continue;
            }
            if !player
                .watched_section
                .load()
                .is_within_distance(entity_chunk.x, entity_chunk.y)
            {
                self.remove_player(player);
                continue;
            }
            let (entity_pos, effective_range) = *lazy_state.get_or_insert_with(|| {
                (
                    self.entity.get_entity().pos.load(),
                    self.get_effective_range(),
                )
            });
            let player_pos = player_entity.pos.load();
            let player_vd = get_view_distance(player).get() as i32;
            self.update_player_in_view(
                player,
                player_pos,
                player_vd,
                entity_chunk,
                entity_pos,
                effective_range,
                true,
                world,
            );
        }
    }

    fn update_players_from_snapshots(
        &self,
        snapshots: &[PlayerViewSnapshot<'_>],
        world: &World,
        chunk_changed: bool,
    ) {
        if snapshots.is_empty() {
            return;
        }
        let entity_chunk = self.entity.get_entity().chunk_pos.load();
        let mut lazy_state: Option<(Vector3<f64>, u32)> = None;
        for snap in snapshots {
            if snap.entity_id == self.entity_id {
                continue;
            }
            if self.try_pair_sublevel(snap.player, entity_chunk, world) {
                continue;
            }
            if !snap
                .watched
                .is_within_distance(entity_chunk.x, entity_chunk.y)
            {
                self.remove_player(snap.player);
                continue;
            }
            let (entity_pos, effective_range) = *lazy_state.get_or_insert_with(|| {
                (
                    self.entity.get_entity().pos.load(),
                    self.get_effective_range(),
                )
            });
            self.update_player_in_view(
                snap.player,
                snap.pos,
                snap.view_distance,
                entity_chunk,
                entity_pos,
                effective_range,
                chunk_changed,
                world,
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn add_pairing(&self, player: &Arc<Player>, world: &World) {
        player.client.try_enqueue_spawn_packet(&self.entity);
        player.try_restore_vehicle(&self.entity);
        let ClientPlatform::Java(client) = player.client.as_ref();

        // If the paired player or living entity is standing on a sub-level,
        // send a plot-local teleport (with `actuallyInSubLevel = false`) so
        // Sable viewers immediately attach it to `sable$plotPosition` and
        // align their `PositionCodec` base with `last_sent_pos`.
        if !crate::world::sublevel::sending_parked_entity()
            && client.has_mod_channel(crate::world::sublevel::sable::DETECT_CHANNEL)
        {
            let target_entity = self.entity.get_entity();
            let sublevel_wire_pos = if let Some(target_player) = self.entity.get_player() {
                world.player_wire_position(target_player.gameprofile.id, target_entity.pos.load())
            } else {
                world.carried_entity_wire_position(self.entity_id, target_entity.pos.load())
            };
            if let Some(wire_pos) = sublevel_wire_pos {
                let tp = CTeleportEntity::new(
                    self.entity_id.into(),
                    wire_pos,
                    Vector3::new(0.0, 0.0, 0.0),
                    target_entity.yaw.load(),
                    target_entity.pitch.load(),
                    &[],
                    target_entity.on_ground.load(Relaxed),
                );
                if let Ok(data) = client.serialize_packet(&tp) {
                    client.try_enqueue_packet(data);
                }
            }
        }

        if let Some(target_player) = self.entity.get_player() {
            let skin_parts = target_player.config.load().skin_parts;
            let target_entity = target_player.get_entity();
            let target_id = target_entity.entity_id;

            let version = CURRENT_MC_VERSION;
            let mut buf = Vec::new();
            for meta in [
                Metadata::new(
                    pumpkin_data::tracked_data::player::PLAYER_MODE_CUSTOMISATION,
                    skin_parts,
                ),
                Metadata::new(
                    pumpkin_data::tracked_data::player::PLAYER_MODE_CUSTOMIZATION_ID,
                    skin_parts,
                ),
            ] {
                let _ = meta.write(&mut buf, &version);
            }
            buf.put_u8(255);
            let meta_packet = CSetEntityMetadata::new(target_id.into(), buf.into());
            if let Ok(packet_data) = JavaClient::serialize_packet_for_version(&meta_packet, version)
            {
                client.try_enqueue_packet(packet_data);
            }

            let head_yaw = target_entity.head_yaw.load();
            // TODO: use `pumpkin_util::math::pack_degrees`.
            let head_rot_packet = CHeadRot::new(
                target_id.into(),
                (head_yaw * 256.0 / 360.0).rem_euclid(256.0) as u8,
            );
            if let Ok(data) = client.serialize_packet(&head_rot_packet) {
                client.try_enqueue_packet(data);
            }
        } else if self.entity.get_living_entity().is_some() {
            let head_yaw = self.entity.get_entity().head_yaw.load();
            // TODO: use `pumpkin_util::math::pack_degrees`.
            let head_rot_packet = CHeadRot::new(
                self.entity_id.into(),
                (head_yaw * 256.0 / 360.0).rem_euclid(256.0) as u8,
            );
            if let Ok(data) = client.serialize_packet(&head_rot_packet) {
                client.try_enqueue_packet(data);
            }
        }

        let vel = self.entity.get_entity().velocity.load();
        if vel.length_squared() > 1e-4 {
            let motion = CEntityVelocity::new(self.entity_id.into(), vel);
            if let Ok(data) = client.serialize_packet(&motion) {
                client.try_enqueue_packet(data);
            }
        }

        let version = CURRENT_MC_VERSION;
        if let Some(non_default) = self
            .entity
            .get_entity()
            .synched_data
            .get_non_default_values_for_version(&version)
        {
            let packet = CSetEntityMetadata::new(self.entity_id.into(), non_default);
            if let Ok(packet_data) = JavaClient::serialize_packet_for_version(&packet, version) {
                client.try_enqueue_packet(packet_data);
            }
        }

        if let Some(living) = self.entity.get_living_entity() {
            let mut equipment_list = Vec::new();
            if let Some(target_player) = self.entity.get_player() {
                let held_item = target_player.inventory.held_item();
                if !held_item.is_empty() {
                    equipment_list.push((
                        pumpkin_data::data_component_impl::EquipmentSlot::MAIN_HAND.discriminant(),
                        held_item,
                    ));
                }
            }
            if let Ok(equipment_guard) = living.entity_equipment.try_lock() {
                for (slot, item_stack) in &equipment_guard.equipment {
                    if !item_stack.is_empty() {
                        equipment_list.push((slot.discriminant(), item_stack.clone()));
                    }
                }
            }
            if !equipment_list.is_empty() {
                let equipment: Vec<(i8, ItemStackSerializer)> = equipment_list
                    .iter()
                    .map(|(slot, stack)| (*slot, ItemStackSerializer::from(stack.clone())))
                    .collect();
                let packet = CSetEquipment::new(self.entity_id.into(), equipment);
                if let Ok(data) = client.serialize_packet(&packet) {
                    client.try_enqueue_packet(data);
                }
            }
        }

        if let Ok(passengers) = self.entity.get_entity().passengers.try_lock()
            && !passengers.is_empty()
        {
            let passenger_ids: Vec<VarInt> = passengers
                .iter()
                .map(|p| VarInt(p.get_entity().entity_id))
                .collect();
            let packet = CSetPassengers::new(VarInt(self.entity_id), &passenger_ids);
            if let Ok(data) = client.serialize_packet(&packet) {
                client.try_enqueue_packet(data);
            }
        }

        if let Ok(vehicle_guard) = self.entity.get_entity().vehicle.try_lock()
            && let Some(vehicle) = vehicle_guard.as_ref().and_then(std::sync::Weak::upgrade)
            && let Ok(vehicle_passengers) = vehicle.get_entity().passengers.try_lock()
        {
            let passenger_ids: Vec<VarInt> = vehicle_passengers
                .iter()
                .map(|p| VarInt(p.get_entity().entity_id))
                .collect();
            let packet =
                CSetPassengers::new(VarInt(vehicle.get_entity().entity_id), &passenger_ids);
            if let Ok(data) = client.serialize_packet(&packet) {
                client.try_enqueue_packet(data);
            }
        }
    }

    pub fn remove_pairing(&self, player: &Player) {
        let entity_ids = [self.entity_id.into()];
        let ClientPlatform::Java(client) = player.client.as_ref();
        let packet = CRemoveEntities::new(&entity_ids);
        if let Ok(data) = client.serialize_packet(&packet) {
            client.try_enqueue_packet(data);
        }
    }

    fn take_seen_by(&self) -> FxHashMap<Uuid, Arc<Player>> {
        let mut guard = self
            .seen_by
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    pub fn broadcast_removed(&self, _world: &World) {
        let seen_by = self.take_seen_by();
        if seen_by.is_empty() {
            return;
        }
        let entity_ids = [self.entity_id.into()];
        let je_packet = CRemoveEntities::new(&entity_ids);
        World::broadcast_java_players(&je_packet, seen_by.values());
    }

    /// Vanilla `TrackedEntity.removePlayer`: despawn on the client, only if it was paired.
    pub fn remove_player(&self, player: &Player) {
        if !self
            .seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&player.gameprofile.id)
        {
            return;
        }
        let removed = self
            .seen_by
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&player.gameprofile.id)
            .is_some();
        if removed {
            self.remove_pairing(player);
        }
    }

    /// Forgets the player as a viewer without a removal packet; the client already dropped it.
    pub fn forget_player(&self, player: &Player) {
        if !self
            .seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&player.gameprofile.id)
        {
            return;
        }
        self.seen_by
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&player.gameprofile.id);
    }

    pub fn send_to_tracking_players<P: ClientPacket + Sync>(&self, packet: &P, _world: &World) {
        let seen_by = self
            .seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen_by.is_empty() {
            return;
        }
        World::broadcast_java_players(packet, seen_by.values());
    }

    pub fn send_to_tracking_players_and_self<P: ClientPacket + Sync>(
        &self,
        packet: &P,
        world: &World,
    ) {
        self.send_to_tracking_players(packet, world);
        if let Some(player) = self.entity.get_player() {
            player.try_send_client_packet(packet);
        }
    }

    pub fn send_to_tracking_players_filtered<P: ClientPacket + Sync, F: Fn(&Player) -> bool>(
        &self,
        packet: &P,
        _world: &World,
        filter: F,
    ) {
        let seen_by = self
            .seen_by
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen_by.is_empty() {
            return;
        }
        World::broadcast_java_players(packet, seen_by.values().filter(|p| filter(p)));
    }
}

type PendingRemovals = FxHashMap<Uuid, (Arc<Player>, Vec<VarInt>)>;

pub struct EntityTracker {
    pub entity_map: DashMap<i32, Arc<TrackedEntity>>,
    removal_batch_depth: AtomicU32,
    pending_removals: std::sync::Mutex<PendingRemovals>,
}

impl Default for EntityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entity_map: DashMap::new(),
            removal_batch_depth: AtomicU32::new(0),
            pending_removals: std::sync::Mutex::new(FxHashMap::default()),
        }
    }

    /// Defers `CRemoveEntities` packets so all entity removals within a tick phase
    /// flush together in one packet per viewer (after block updates).
    pub fn begin_removal_batch(&self) {
        self.removal_batch_depth.fetch_add(1, Ordering::AcqRel);
    }

    #[must_use]
    pub fn is_removal_batch_active(&self) -> bool {
        self.removal_batch_depth.load(Ordering::Acquire) > 0
    }

    /// Ends a deferred removal batch and sends one batched `CRemoveEntities` packet
    /// to each affected viewer.
    pub fn end_removal_batch(&self) {
        if self.removal_batch_depth.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        let removals = {
            let mut guard = self
                .pending_removals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return;
            }
            std::mem::take(&mut *guard)
        };
        for (_, (player, entity_ids)) in removals {
            if entity_ids.is_empty() {
                continue;
            }
            let ClientPlatform::Java(client) = player.client.as_ref();
            let packet = CRemoveEntities::new(&entity_ids);
            if let Ok(data) = client.serialize_packet(&packet) {
                client.try_enqueue_packet(data);
            }
        }
    }

    #[must_use]
    pub fn get_tracked_entity(&self, entity_id: i32) -> Option<Arc<TrackedEntity>> {
        self.entity_map.get(&entity_id).map(|r| r.value().clone())
    }

    #[must_use]
    pub fn has_entity_with_id(&self, entity_id: i32) -> bool {
        self.entity_map.contains_key(&entity_id)
    }

    #[must_use]
    pub fn is_tracked_by_any_player(&self, entity_id: i32) -> bool {
        self.entity_map
            .get(&entity_id)
            .is_some_and(|t| t.has_viewers())
    }

    pub fn for_each_entity_tracked_by<F: FnMut(&Arc<dyn EntityBase>)>(
        &self,
        player: &Player,
        mut f: F,
    ) {
        for entry in &self.entity_map {
            if entry.value().is_seen_by(&player.gameprofile.id) {
                f(&entry.value().entity);
            }
        }
    }

    pub fn add_entity(&self, entity: &Arc<dyn EntityBase>, world: &World) {
        let entity_type = entity.get_entity().entity_type;
        let range = entity_type.client_tracking_range;
        if range == 0 {
            return;
        }
        let update_interval = entity_type.update_interval;
        let track_deltas = entity_type.track_deltas;
        let entity_id = entity.get_entity().entity_id;

        let tracked = Arc::new(TrackedEntity::new(
            entity.clone(),
            range,
            update_interval,
            track_deltas,
        ));
        self.entity_map.insert(entity_id, tracked.clone());

        let players = world.players.load();
        tracked.update_players(players.as_ref(), world);
    }

    /// Must only be called after the player's own `CLogin` packet has been sent.
    pub fn pair_new_player_with_tracked_entities(&self, player_arc: &Arc<Player>, world: &World) {
        let entity_id = player_arc.get_entity().entity_id;
        for entry in &self.entity_map {
            if *entry.key() != entity_id {
                entry.value().update_player(player_arc, world);
            }
        }
    }

    /// Vanilla `PlayerList.respawn` -> viewers drop the dead entity, then spawn it fresh.
    pub fn respawn_entity(&self, entity: &Arc<dyn EntityBase>, world: &World) {
        if let Some((_, tracked)) = self.entity_map.remove(&entity.get_entity().entity_id) {
            tracked.broadcast_removed(world);
        }
        self.add_entity(entity, world);
    }

    /// Vanilla `PlayerList.respawn` recreates the player -> forget and re-pair it as a viewer.
    pub fn repair_respawned_player(&self, player: &Arc<Player>, world: &World) {
        let entity_id = player.get_entity().entity_id;
        for entry in &self.entity_map {
            if *entry.key() != entity_id {
                entry.value().forget_player(player);
                entry.value().update_player(player, world);
            }
        }
    }

    /// Pairs entities in chunks whose packet was just queued for `player`.
    pub fn update_player_chunks(
        &self,
        player: &Arc<Player>,
        world: &World,
        chunks: &[Vector2<i32>],
    ) {
        if chunks.is_empty() {
            return;
        }
        let chunks: FxHashSet<_> = chunks.iter().copied().collect();
        self.update_player_matching_chunks(player, world, |chunk| chunks.contains(&chunk));
    }

    /// Pairs or unpairs entities whose chunk matches `matches` for `player`.
    pub fn update_player_matching_chunks(
        &self,
        player: &Arc<Player>,
        world: &World,
        mut matches: impl FnMut(Vector2<i32>) -> bool,
    ) {
        let entity_id = player.get_entity().entity_id;
        for entry in &self.entity_map {
            if *entry.key() != entity_id
                && matches(entry.value().entity.get_entity().chunk_pos.load())
            {
                entry.value().update_player(player, world);
            }
        }
    }

    pub fn remove_entity(&self, entity: &dyn EntityBase, world: &World) {
        let entity_id = entity.get_entity().entity_id;
        let is_player = entity.get_player().is_some_and(|player| {
            for entry in &self.entity_map {
                entry.value().remove_player(player);
            }
            true
        });

        if let Some((_, tracked)) = self.entity_map.remove(&entity_id) {
            if !is_player && self.is_removal_batch_active() {
                let seen_by = tracked.take_seen_by();
                if !seen_by.is_empty() {
                    let mut guard = self
                        .pending_removals
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let id = VarInt(entity_id);
                    for (uuid, player) in seen_by {
                        guard
                            .entry(uuid)
                            .or_insert_with(|| (player, Vec::new()))
                            .1
                            .push(id);
                    }
                }
            } else {
                tracked.broadcast_removed(world);
            }
        }
    }

    pub fn update_player_position(&self, player: &Arc<Player>, _world: &World) {
        let player_id = player.get_entity().entity_id;
        if let Some(tracked) = self.entity_map.get(&player_id) {
            tracked.pos_dirty.store(true, Relaxed);
        }
    }

    pub fn update_entity_position(&self, entity: &dyn EntityBase, world: &World) {
        if let Some(tracked) = self.entity_map.get(&entity.get_entity().entity_id) {
            let pos = entity.get_entity().pos.load();
            let new_pos = Vector3::new(
                get_section_cord(pos.x.floor() as i32),
                get_section_cord(pos.y.floor() as i32),
                get_section_cord(pos.z.floor() as i32),
            );
            tracked.last_section_pos.store(new_pos);
            let players = world.players.load();
            tracked.update_players(players.as_ref(), world);
        }
    }

    pub fn update_all(&self, world: &World) {
        let players = world.players.load();
        if players.is_empty() {
            return;
        }
        let all_snapshots: Vec<PlayerViewSnapshot<'_>> = players
            .iter()
            .map(|player| {
                let entity = player.get_entity();
                PlayerViewSnapshot {
                    player,
                    entity_id: entity.entity_id,
                    pos: entity.pos.load(),
                    watched: player.watched_section.load(),
                    view_distance: get_view_distance(player).get() as i32,
                }
            })
            .collect();

        let tracked_entities: Vec<Arc<TrackedEntity>> = self
            .entity_map
            .iter()
            .map(|entry| entry.value().clone())
            .collect();

        let mut entity_moved = vec![false; tracked_entities.len()];
        let moved_player_ids: FxHashSet<i32> = tracked_entities
            .par_iter()
            .zip(entity_moved.par_iter_mut())
            .filter_map(|(tracked, moved_slot)| {
                let pos = tracked.entity.get_entity().pos.load();
                let new_pos = Vector3::new(
                    get_section_cord(pos.x.floor() as i32),
                    get_section_cord(pos.y.floor() as i32),
                    get_section_cord(pos.z.floor() as i32),
                );
                let old_pos = tracked.last_section_pos.load();
                let section_changed = old_pos != new_pos;
                let sub_section_moved = tracked.pos_dirty.swap(false, Relaxed);
                if !section_changed && !sub_section_moved {
                    None
                } else {
                    let chunk_changed = old_pos.x != new_pos.x || old_pos.z != new_pos.z;
                    if section_changed {
                        tracked.last_section_pos.store(new_pos);
                    }
                    // Player tracking distance is purely horizontal (X/Z); Y-only
                    // section crossings (e.g. falling sand) cannot change pairing.
                    if chunk_changed || sub_section_moved {
                        *moved_slot = true;
                        tracked.update_players_from_snapshots(&all_snapshots, world, chunk_changed);
                        tracked.entity.get_player().map(|_| tracked.entity_id)
                    } else {
                        None
                    }
                }
            })
            .collect();

        if !moved_player_ids.is_empty() {
            let moved_snapshots: Vec<PlayerViewSnapshot<'_>> = all_snapshots
                .iter()
                .copied()
                .filter(|snap| moved_player_ids.contains(&snap.entity_id))
                .collect();
            tracked_entities
                .par_iter()
                .zip(entity_moved.par_iter())
                .for_each(|(tracked, &moved)| {
                    if !moved {
                        tracked.update_players_from_snapshots(&moved_snapshots, world, false);
                    }
                });
        }

        tracked_entities.par_iter().for_each(|tracked| {
            if tracked.entity.get_player().is_none() {
                tracked.send_changes(world);
            } else if tracked.entity.get_entity().synched_data.is_dirty() {
                tracked.entity.get_entity().send_dirty_entity_data();
            }
        });
    }
}
