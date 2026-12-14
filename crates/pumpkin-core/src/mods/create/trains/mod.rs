//! Create's railway system: tracks, Bezier curves, track graphs, stations,
//! signals, observers, bogeys, train controls, carriage contraptions, and
//! `data/create_tracks.dat` persistence.
//!
//! Ported from `com.simibubi.create.content.trains` and
//! `content.contraptions.actors.trainControls` (Create 6.0.10, MIT licensed).

pub mod graph;
pub mod station;
pub mod track;
pub mod train;

use std::path::Path;
use std::sync::Arc;

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::modded_component::{ModdedComponentCodec, register_modded_component};
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockRegistry;
use crate::entity::player::Player;
use crate::item::registry::ItemRegistry;
use crate::server::Server;

/// Modded data components carried by track & train items.
pub const TRACK_CONNECTING_FROM: &str = "create:track_connecting_from";
pub const TRACK_EXTEND_CURVE: &str = "create:track_extend_curve";
pub const TARGET_SELECTED_POS: &str = "create:track_targeting_item_selected_pos";
pub const TARGET_SELECTED_DIR: &str = "create:track_targeting_item_selected_direction";
pub const TARGET_BEZIER: &str = "create:track_targeting_item_bezier";
pub const TRAIN_SCHEDULE: &str = "create:train_schedule";

/// Registers the train/track item data component codecs.
pub fn register_components() {
    register_modded_component(TRACK_CONNECTING_FROM, ModdedComponentCodec::ConnectingFrom);
    register_modded_component(TRACK_EXTEND_CURVE, ModdedComponentCodec::Bool);
    register_modded_component(TARGET_SELECTED_POS, ModdedComponentCodec::BlockPos);
    register_modded_component(TARGET_SELECTED_DIR, ModdedComponentCodec::Bool);
    register_modded_component(
        TARGET_BEZIER,
        ModdedComponentCodec::BezierTrackPointLocation,
    );
    register_modded_component(TRAIN_SCHEDULE, ModdedComponentCodec::CompoundTag);
}

/// Registers train/track item behaviours.
pub fn register_items(items: &mut ItemRegistry) {
    items.register(track::TrackBlockItem);
    items.register(station::TrackTargetingItem);
}

/// Registers all 8 train/track block behaviours.
pub fn register_blocks(blocks: &mut BlockRegistry) {
    blocks.register(track::TrackBlock);
    blocks.register(track::FakeTrackBlock);
    blocks.register(station::StationBlock);
    blocks.register(station::SignalBlock);
    blocks.register(station::TrackObserverBlock);
    blocks.register(station::StandardBogeyBlock::<false>);
    blocks.register(station::StandardBogeyBlock::<true>);
    blocks.register(station::ControlsBlock);
}

/// Creates a fresh train/track block entity by registry ID.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    track::create_block_entity(kind, position)
        .or_else(|| station::create_block_entity(kind, position))
}

/// Restores a train/track block entity from NBT.
#[must_use]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    track::block_entity_from_nbt(kind, nbt, position)
        .or_else(|| station::block_entity_from_nbt(kind, nbt, position))
}

/// Per-server-tick update for trains, manual controls, and deferred roll calls.
pub fn tick_server(server: &Server) {
    train::tick_all(server);
}

/// Syncs track graphs, signal edge groups, and trains to a joining player.
pub fn on_player_join(player: &Player) {
    graph::sync_all_to_player(player);
    train::sync_all_trains_to_player(player);
}

/// Loads `<world>/data/create_tracks.dat`.
pub fn load_saved_data(level_root: &Path) {
    graph::load_saved_data(level_root);
}

/// Saves `<world>/data/create_tracks.dat`.
pub fn save_saved_data(level_root: &Path) {
    graph::save_saved_data(level_root);
}
