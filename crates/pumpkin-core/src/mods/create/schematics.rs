//! Create's server-side schematic upload loader, `StructureTemplate` capture and
//! placement packets (`create:upload_schematic`, `create:instant_schematic`,
//! `create:sync_schematic`, `create:place_schematic`).
//!
//! Ported from `com.simibubi.create.content.schematics`
//! (`ServerSchematicLoader`, `SchematicItem`, `SchematicPrinter`,
//! `SchematicUploadPacket`, `InstantSchematicPacket`, `SchematicSyncPacket`,
//! `SchematicPlacePacket`) (Create 6.0.10, MIT licensed).

use std::collections::HashMap;
use std::io::{Cursor, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockStateId, mods};
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_nbt::{Nbt, deserializer::NbtReadHelperJava};
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::modded_component::{ModdedComponentCodec, register_modded_component};
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::contraption::entity::{block_state_to_nbt, nbt_to_block_state};
use super::equipment;
use super::logistics::inventory;
use crate::entity::player::Player;
use crate::mods::is_item;
use crate::world::World;

/// Data component IDs carried by `create:schematic`.
pub const SCHEMATIC_DEPLOYED: &str = "create:schematic_deployed";
pub const SCHEMATIC_OWNER: &str = "create:schematic_owner";
pub const SCHEMATIC_FILE: &str = "create:schematic_file";
pub const SCHEMATIC_ANCHOR: &str = "create:schematic_anchor";
pub const SCHEMATIC_ROTATION: &str = "create:schematic_rotation";
pub const SCHEMATIC_MIRROR: &str = "create:schematic_mirror";
pub const SCHEMATIC_BOUNDS: &str = "create:schematic_bounds";
pub const SCHEMATIC_HASH: &str = "create:schematic_hash";

/// C2S packet channels (`AllPackets`).
pub const UPLOAD_SCHEMATIC: &str = "create:upload_schematic";
pub const INSTANT_SCHEMATIC: &str = "create:instant_schematic";
pub const SYNC_SCHEMATIC: &str = "create:sync_schematic";
pub const PLACE_SCHEMATIC: &str = "create:place_schematic";

/// `CSchematics` defaults.
const MAX_SCHEMATICS_PER_PLAYER: usize = 10;
const MAX_SCHEMATIC_BYTES: usize = 256_000;
const MAX_PACKET_CHUNK: usize = 4096;
const MAX_INSTANT_VOLUME: i64 = 65_536;
const DATA_VERSION_1_21_1: i32 = 3955;

/// Registers the 8 data component codecs carried by `create:schematic`.
pub fn register_components() {
    register_modded_component(SCHEMATIC_DEPLOYED, ModdedComponentCodec::Bool);
    register_modded_component(SCHEMATIC_OWNER, ModdedComponentCodec::String);
    register_modded_component(SCHEMATIC_FILE, ModdedComponentCodec::String);
    register_modded_component(SCHEMATIC_ANCHOR, ModdedComponentCodec::BlockPos);
    register_modded_component(SCHEMATIC_ROTATION, ModdedComponentCodec::Rotation);
    register_modded_component(SCHEMATIC_MIRROR, ModdedComponentCodec::Mirror);
    register_modded_component(SCHEMATIC_BOUNDS, ModdedComponentCodec::Vec3i);
    register_modded_component(SCHEMATIC_HASH, ModdedComponentCodec::IntBe);
}

struct ActiveUpload {
    file_name: String,
    target_path: PathBuf,
    table_pos: BlockPos,
    expected_size: usize,
    buffer: Vec<u8>,
}

static ACTIVE_UPLOADS: OnceLock<Mutex<HashMap<Uuid, ActiveUpload>>> = OnceLock::new();

fn uploads() -> &'static Mutex<HashMap<Uuid, ActiveUpload>> {
    ACTIVE_UPLOADS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Validates a player-supplied schematic filename (must end with `.nbt`, no path traversal).
#[must_use]
pub fn safe_schematic_path(player_name: &str, file_name: &str) -> Option<PathBuf> {
    if file_name.is_empty()
        || file_name.len() > 256
        || !Path::new(file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("nbt"))
    {
        return None;
    }
    let clean_player: String = player_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    if clean_player.is_empty() {
        return None;
    }
    let rel = Path::new(file_name);
    let mut comps = rel.components();
    if rel.is_absolute()
        || !matches!(comps.next(), Some(Component::Normal(_)))
        || comps.next().is_some()
        || file_name.contains(['/', '\\'])
    {
        return None;
    }
    let base = PathBuf::from("schematics")
        .join("uploaded")
        .join(clean_player);
    Some(base.join(rel))
}

fn evict_oldest_if_full(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((e.path(), meta.modified().ok()?))
        })
        .collect();
    if files.len() < MAX_SCHEMATICS_PER_PLAYER {
        return;
    }
    files.sort_by_key(|(_, mtime)| *mtime);
    for (path, _) in files
        .iter()
        .take(files.len() + 1 - MAX_SCHEMATICS_PER_PLAYER)
    {
        let _ = std::fs::remove_file(path);
    }
}

/// Builds a `create:schematic` item pointing at `(owner, file, bounds)`.
#[must_use]
pub fn make_schematic_item(owner: &str, file: &str, bounds: [i32; 3]) -> ItemStack {
    let Some(item) = Item::from_registry_key("create:schematic") else {
        return ItemStack::EMPTY.clone();
    };
    let mut stack = ItemStack::new(1, item);
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_DEPLOYED) {
        stack.set_modded_component(id, NbtTag::Byte(0));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_OWNER) {
        stack.set_modded_component(id, NbtTag::String(owner.into()));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_FILE) {
        stack.set_modded_component(id, NbtTag::String(file.into()));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_ANCHOR) {
        stack.set_modded_component(id, NbtTag::IntArray(vec![0, 0, 0]));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_ROTATION) {
        stack.set_modded_component(id, NbtTag::String("none".into()));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_MIRROR) {
        stack.set_modded_component(id, NbtTag::String("none".into()));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_BOUNDS) {
        stack.set_modded_component(id, NbtTag::IntArray(bounds.to_vec()));
    }
    stack
}

/// Decoded structure template dimensions and non-empty block placements.
pub type StructureBlocks = ([i32; 3], Vec<(BlockPos, BlockStateId)>);

/// Reads a GZIP-compressed vanilla `StructureTemplate` `.nbt` file into `(size, blocks)`.
#[must_use]
pub fn read_structure_template(path: &Path) -> Option<StructureBlocks> {
    let raw = std::fs::read(path).ok()?;
    let mut decoder = GzDecoder::new(raw.as_slice());
    let mut uncompressed = Vec::new();
    decoder
        .by_ref()
        .take(4 * 1024 * 1024)
        .read_to_end(&mut uncompressed)
        .ok()?;
    let mut cursor = Cursor::new(uncompressed);
    let mut reader = NbtReadHelperJava::new(&mut cursor);
    let nbt = Nbt::read(&mut reader).ok()?;
    let root = &nbt.root_tag;

    let size_list = root.get_list("size")?;
    let sx = size_list.first().and_then(NbtTag::extract_int).unwrap_or(1);
    let sy = size_list.get(1).and_then(NbtTag::extract_int).unwrap_or(1);
    let sz = size_list.get(2).and_then(NbtTag::extract_int).unwrap_or(1);

    let palette: Vec<BlockStateId> = root
        .get_list("palette")
        .unwrap_or(&[])
        .iter()
        .map(|t| {
            t.extract_compound()
                .and_then(nbt_to_block_state)
                .unwrap_or(Block::AIR.default_state.id)
        })
        .collect();

    let mut blocks = Vec::new();
    for entry in root.get_list("blocks").unwrap_or(&[]) {
        let Some(c) = entry.extract_compound() else {
            continue;
        };
        let Some(pos_list) = c.get_list("pos") else {
            continue;
        };
        let (Some(x), Some(y), Some(z)) = (
            pos_list.first().and_then(NbtTag::extract_int),
            pos_list.get(1).and_then(NbtTag::extract_int),
            pos_list.get(2).and_then(NbtTag::extract_int),
        ) else {
            continue;
        };
        let state_idx = c.get_int("state").unwrap_or(0).max(0) as usize;
        let state = palette
            .get(state_idx)
            .copied()
            .unwrap_or(Block::AIR.default_state.id);
        blocks.push((BlockPos::new(x, y, z), state));
    }
    Some(([sx, sy, sz], blocks))
}

fn transform_pos(local: BlockPos, size: [i32; 3], mirror: &str, rotation: &str) -> BlockPos {
    let mut x = local.0.x;
    let y = local.0.y;
    let mut z = local.0.z;
    match mirror {
        "left_right" => z = (size[2] - 1) - z,
        "front_back" => x = (size[0] - 1) - x,
        _ => {}
    }
    let (rx, rz) = match rotation {
        "clockwise_90" => (-z, x),
        "180" | "clockwise_180" => (-x, -z),
        "counterclockwise_90" => (z, -x),
        _ => (x, z),
    };
    BlockPos::new(rx, y, rz)
}

/// C2S `create:upload_schematic` (`SchematicUploadPacket`).
#[expect(clippy::too_many_lines)]
pub fn handle_upload_schematic(player: &Player, mut data: &[u8]) {
    let Ok(code) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(size) = data.get_var_long().map(|v| v.0) else {
        return;
    };
    let schematic = if data.get_bool().unwrap_or(false) {
        data.get_str_bounded(256).ok().map(String::from)
    } else {
        None
    };
    let chunk = if data.get_bool().unwrap_or(false) {
        let Ok(raw_len) = data.get_var_int().map(|v| v.0) else {
            return;
        };
        let Ok(len) = usize::try_from(raw_len) else {
            return;
        };
        if len > MAX_PACKET_CHUNK || data.len() < len {
            return;
        }
        Some(data[..len].to_vec())
    } else {
        None
    };

    let uid = player.gameprofile.id;
    let world = player.world();
    match code {
        // BEGIN
        0 => {
            let Some(file_name) = schematic else {
                return;
            };
            let Ok(expected) = usize::try_from(size) else {
                return;
            };
            if expected == 0 || expected > MAX_SCHEMATIC_BYTES {
                return;
            }
            let Some(table_pos) = equipment::open_schematic_table_pos(player) else {
                return;
            };
            let Some(target_path) = safe_schematic_path(&player.gameprofile.name, &file_name)
            else {
                return;
            };
            if let Some(parent) = target_path.parent() {
                let _ = std::fs::create_dir_all(parent);
                evict_oldest_if_full(parent);
            }
            let _ = std::fs::remove_file(&target_path);
            if let Some(table) = equipment::table_at(&world, &table_pos) {
                table.start_upload(&world, &file_name);
            }
            uploads()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    uid,
                    ActiveUpload {
                        file_name,
                        target_path,
                        table_pos,
                        expected_size: expected,
                        buffer: Vec::with_capacity(expected.min(MAX_SCHEMATIC_BYTES)),
                    },
                );
        }
        // WRITE
        1 => {
            let Some(bytes) = chunk else {
                return;
            };
            let mut map = uploads()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(active) = map.get_mut(&uid) else {
                return;
            };
            if active.buffer.len() + bytes.len() > active.expected_size {
                let table_pos = active.table_pos;
                map.remove(&uid);
                drop(map);
                if let Some(table) = equipment::table_at(&world, &table_pos) {
                    table.finish_upload(&world, None);
                }
                return;
            }
            active.buffer.extend_from_slice(&bytes);
            let progress = active.buffer.len() as f32 / active.expected_size.max(1) as f32;
            let table_pos = active.table_pos;
            drop(map);
            if let Some(table) = equipment::table_at(&world, &table_pos) {
                table.set_upload_progress(&world, progress);
            }
        }
        // FINISH
        2 => {
            let active = uploads()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&uid);
            let Some(active) = active else {
                return;
            };
            let wrote = std::fs::write(&active.target_path, &active.buffer).is_ok();
            let result_item = wrote.then(|| {
                let bounds =
                    read_structure_template(&active.target_path).map_or([1, 1, 1], |(sz, _)| sz);
                make_schematic_item(&player.gameprofile.name, &active.file_name, bounds)
            });
            if let Some(table) = equipment::table_at(&world, &active.table_pos) {
                table.finish_upload(&world, result_item);
            }
        }
        _ => {}
    }
}

/// C2S `create:instant_schematic` (`InstantSchematicPacket`).
pub fn handle_instant_schematic(player: &Player, mut data: &[u8]) {
    let Ok(name) = data.get_str_bounded(256).map(String::from) else {
        return;
    };
    let Ok(origin) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(bounds) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let slot = player.inventory.get_selected_slot() as usize;
    let held = player.inventory.get_stack(slot);
    if !is_item(&held, "create:schematic_and_quill") {
        return;
    }
    let sx = bounds.0.x.clamp(1, 256);
    let sy = bounds.0.y.clamp(1, 256);
    let sz = bounds.0.z.clamp(1, 256);
    if i64::from(sx) * i64::from(sy) * i64::from(sz) > MAX_INSTANT_VOLUME {
        return;
    }
    let file_name = if Path::new(&name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("nbt"))
    {
        name
    } else {
        format!("{name}.nbt")
    };
    let Some(target_path) = safe_schematic_path(&player.gameprofile.name, &file_name) else {
        return;
    };
    if let Some(parent) = target_path.parent() {
        let _ = std::fs::create_dir_all(parent);
        evict_oldest_if_full(parent);
    }

    let world = player.world();
    let mut palette_idx: HashMap<BlockStateId, i32> = HashMap::new();
    let mut palette_tags: Vec<NbtTag> = Vec::new();
    let mut block_tags: Vec<NbtTag> = Vec::new();
    for dy in 0..sy {
        for dz in 0..sz {
            for dx in 0..sx {
                let p = BlockPos::new(origin.0.x + dx, origin.0.y + dy, origin.0.z + dz);
                let mut state = world.get_block_state_id(&p);
                if Block::from_state_id(state).id == Block::STRUCTURE_VOID.id {
                    state = Block::AIR.default_state.id;
                }
                let idx = *palette_idx.entry(state).or_insert_with(|| {
                    let i = palette_tags.len() as i32;
                    palette_tags.push(block_state_to_nbt(state));
                    i
                });
                let mut b = NbtCompound::new();
                b.put(
                    "pos",
                    NbtTag::List(vec![NbtTag::Int(dx), NbtTag::Int(dy), NbtTag::Int(dz)]),
                );
                b.put_int("state", idx);
                block_tags.push(NbtTag::Compound(b));
            }
        }
    }

    let mut root = NbtCompound::new();
    root.put_int("DataVersion", DATA_VERSION_1_21_1);
    root.put(
        "size",
        NbtTag::List(vec![NbtTag::Int(sx), NbtTag::Int(sy), NbtTag::Int(sz)]),
    );
    root.put("palette", NbtTag::List(palette_tags));
    root.put("blocks", NbtTag::List(block_tags));
    root.put("entities", NbtTag::List(Vec::new()));

    let mut gz_buf = Vec::new();
    let mut enc = GzEncoder::new(&mut gz_buf, Compression::default());
    let raw_nbt = Nbt::new(String::new(), root).write();
    if enc.write_all(&raw_nbt).is_ok() && enc.finish().is_ok() {
        let _ = std::fs::write(&target_path, &gz_buf);
        let schematic_stack =
            make_schematic_item(&player.gameprofile.name, &file_name, [sx, sy, sz]);
        player.inventory.set_stack(slot, schematic_stack);
    }
}

/// C2S `create:sync_schematic` (`SchematicSyncPacket`).
pub fn handle_sync_schematic(player: &Player, mut data: &[u8]) {
    let Ok(slot_raw) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(deployed) = data.get_bool() else {
        return;
    };
    let Ok(anchor) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let Ok(rot_ord) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let Ok(mir_ord) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    let slot = if slot_raw < 0 {
        player.inventory.get_selected_slot() as usize
    } else if (slot_raw as usize) < 36 {
        slot_raw as usize
    } else {
        return;
    };
    let stack = player.inventory.get_stack(slot);
    if !is_item(&stack, "create:schematic") {
        return;
    }
    let rot_str = match rot_ord {
        1 => "clockwise_90",
        2 => "180",
        3 => "counterclockwise_90",
        _ => "none",
    };
    let mir_str = match mir_ord {
        1 => "left_right",
        2 => "front_back",
        _ => "none",
    };
    let mut updated = stack;
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_DEPLOYED) {
        updated.set_modded_component(id, NbtTag::Byte(i8::from(deployed)));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_ANCHOR) {
        updated.set_modded_component(
            id,
            NbtTag::IntArray(vec![anchor.0.x, anchor.0.y, anchor.0.z]),
        );
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_ROTATION) {
        updated.set_modded_component(id, NbtTag::String(rot_str.into()));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_MIRROR) {
        updated.set_modded_component(id, NbtTag::String(mir_str.into()));
    }
    if let Some(id) = mods::data_component_type_id(SCHEMATIC_HASH) {
        updated.remove_modded_component(id);
    }
    player.inventory.set_stack(slot, updated);
}

/// C2S `create:place_schematic` (`SchematicPlacePacket`, creative-only instant build).
pub fn handle_place_schematic(player: &Player, mut data: &[u8]) {
    if player.gamemode.load() != GameMode::Creative {
        return;
    }
    let Ok(ser) = ItemStackSerializer::read(&mut data) else {
        return;
    };
    let stack = ser.to_stack();
    if !is_item(&stack, "create:schematic") {
        return;
    }
    let owner = mods::data_component_type_id(SCHEMATIC_OWNER)
        .and_then(|id| stack.get_modded_component(id))
        .and_then(|t| match t {
            NbtTag::String(s) => Some(s.as_ref()),
            _ => None,
        })
        .unwrap_or(&player.gameprofile.name);
    let Some(file) = mods::data_component_type_id(SCHEMATIC_FILE)
        .and_then(|id| stack.get_modded_component(id))
        .and_then(|t| match t {
            NbtTag::String(s) => Some(s.as_ref()),
            _ => None,
        })
    else {
        return;
    };
    let anchor = mods::data_component_type_id(SCHEMATIC_ANCHOR)
        .and_then(|id| stack.get_modded_component(id))
        .and_then(|t| {
            let mut c = NbtCompound::new();
            c.put("a", t.clone());
            inventory::read_block_pos(&c, "a")
        })
        .unwrap_or_else(|| BlockPos::new(0, 0, 0));
    let rotation = mods::data_component_type_id(SCHEMATIC_ROTATION)
        .and_then(|id| stack.get_modded_component(id))
        .and_then(|t| match t {
            NbtTag::String(s) => Some(s.as_ref()),
            _ => None,
        })
        .unwrap_or("none");
    let mirror = mods::data_component_type_id(SCHEMATIC_MIRROR)
        .and_then(|id| stack.get_modded_component(id))
        .and_then(|t| match t {
            NbtTag::String(s) => Some(s.as_ref()),
            _ => None,
        })
        .unwrap_or("none");

    let Some(path) = safe_schematic_path(owner, file) else {
        return;
    };
    let Some((size, blocks)) = read_structure_template(&path) else {
        return;
    };
    let world: Arc<World> = player.world();
    for (local, state) in blocks {
        if Block::from_state_id(state).is_air() {
            continue;
        }
        let rel = transform_pos(local, size, mirror, rotation);
        let target = BlockPos(anchor.0 + rel.0);
        if world.is_in_build_limit(target) {
            world.set_block_state(&target, state, BlockFlags::NOTIFY_ALL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schematic_path_rejects_traversal_and_non_nbt() {
        assert!(safe_schematic_path("alice", "house.nbt").is_some());
        assert!(safe_schematic_path("alice", "../secret.nbt").is_none());
        assert!(safe_schematic_path("alice", "sub/house.nbt").is_none());
        assert!(safe_schematic_path("alice", "house.txt").is_none());
        assert!(safe_schematic_path("..", "house.nbt").is_none());
    }
}
