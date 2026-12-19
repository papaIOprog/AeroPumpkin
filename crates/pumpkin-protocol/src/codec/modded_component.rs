//! The data components of the types a mod adds to the client's registry.
//!
//! A stack keeps their values as NBT (`ItemStack::modded`); a mod tells the
//! server here which of the codecs below each type it wants passed along uses.

use std::borrow::Cow;
use std::cell::Cell;
use std::sync::{OnceLock, RwLock};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::version::JavaMinecraftVersion;

use crate::VarInt;
use crate::codec::item_stack_seralizer::ItemStackSerializer;
use crate::ser::{NetworkReadExt, NetworkWriteExt, ReadingError, WritingError};

/// `ItemContainerContents.MAX_SIZE`: the most slots a container component holds.
const MAX_CONTAINER_SLOTS: usize = 256;
/// `ByteBufCodecs.STRING_UTF8` max length (vanilla 32767 characters).
const MAX_STRING_LEN: usize = 32767;
/// Bounds on `PackageOrder` / `CraftingEntry` lists decoded from the wire.
const MAX_ORDER_ENTRIES: usize = 256;
const MAX_CRAFT_ENTRIES: usize = 64;
/// Bounds on `ClipboardContent` pages and entries decoded from the wire.
const MAX_CLIPBOARD_PAGES: usize = 64;
const MAX_CLIPBOARD_ENTRIES: usize = 64;
/// Bounds on `ToolboxInventory` slots and filters.
const MAX_TOOLBOX_SLOTS: usize = 32;
const MAX_TOOLBOX_FILTERS: usize = 8;
/// The deepest container component nesting accepted from the wire.
const MAX_CONTAINER_DEPTH: u8 = 8;

thread_local! {
    static CONTAINER_DEPTH: Cell<u8> = const { Cell::new(0) };
}

struct DepthGuard;

impl DepthGuard {
    fn enter() -> Result<Self, ReadingError> {
        CONTAINER_DEPTH.with(|depth| {
            let current = depth.get();
            if current >= MAX_CONTAINER_DEPTH {
                return Err(ReadingError::Message(
                    "Nested container components went too deep".into(),
                ));
            }
            depth.set(current + 1);
            Ok(Self)
        })
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        CONTAINER_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// How the value of one of a mod's data component types is read from and
/// written to an item stack. The NBT it is kept as is the codec's own.
#[derive(Clone, Copy)]
pub enum ModdedComponentCodec {
    /// `BlockPos.CODEC` with `BlockPos.STREAM_CODEC`: `[x, y, z]` as NBT, a
    /// packed long on the wire.
    BlockPos,
    /// `Codec.BOOL` with `ByteBufCodecs.BOOL`: a byte (`0` or `1`) as NBT and
    /// on the wire.
    Bool,
    /// `Codec.STRING` with `ByteBufCodecs.STRING_UTF8`: UTF-8 string as NBT
    /// and on the wire.
    String,
    /// `ItemContainerContents.CODEC` with `ItemContainerContents.STREAM_CODEC`:
    /// a list of `{slot, item}` compounds as NBT, and `VarInt(len)` optional
    /// item stacks on the wire.
    ItemContainerContents,
    /// Create's `PackageItem.PackageOrderData` (`create:package_order_data`).
    PackageOrderData,
    /// Create's `PackageOrderWithCrafts` (`create:package_order_context`).
    PackageOrderContext,
    /// `ExtraCodecs.NON_NEGATIVE_INT` with `ByteBufCodecs.VAR_INT` (`create:banktank_air`).
    VarInt,
    /// `Codec.INT` with `ByteBufCodecs.INT` (big-endian `i32`, `create:schematic_hash`).
    IntBe,
    /// `UUIDUtil.CODEC` (`IntArray[4]`) with `UUIDUtil.STREAM_CODEC` (two `i64` BE, `create:toolbox_uuid`).
    Uuid,
    /// `GlobalPos.CODEC` (`{ dim, pos }`) with `GlobalPos.STREAM_CODEC` (the
    /// `minecraft:dimension` id as a varint, then a packed `BlockPos`;
    /// `simulated:last_player_death_location`).
    GlobalPos,
    /// `Vec3i.CODEC` (`IntArray[3]`) with `CatnipStreamCodecs.VEC3I` (three `i32` BE, `create:schematic_bounds`).
    Vec3i,
    /// `ClickToLinkData` (`create:click_to_link_data`): `{ selected_pos, selected_dim }` / `BlockPos + ResourceLocation`.
    ClickToLinkData,
    /// `ToolboxInventory` (`create:toolbox_inventory`): `ItemSlots` + 8 optional filter stacks.
    ToolboxInventory,
    /// `ClipboardContent` (`create:clipboard_content`): type, pages, read-only, prev page, copied values.
    ClipboardContent,
    /// `SchematicannonOptions` (`create:schematicannon_options`): `replaceMode: i32 BE, skipMissing: bool, replaceBlockEntities: bool`.
    SchematicannonOptions,
    /// `Rotation.CODEC` (string) with `CatnipStreamCodecs.ROTATION` (`VarInt` 0..3).
    Rotation,
    /// `Mirror.CODEC` (string) with `CatnipStreamCodecs.MIRROR` (`VarInt` 0..2).
    Mirror,
    /// `ConnectingFrom` (`create:track_connecting_from`): `BlockPos + 3 * Vec3`.
    ConnectingFrom,
    /// `BezierTrackPointLocation` (`create:track_targeting_item_bezier`): `BlockPos + i32 BE`.
    BezierTrackPointLocation,
    /// Unnamed network NBT `CompoundTag` (`create:train_schedule`).
    CompoundTag,
}

impl ModdedComponentCodec {
    #[expect(clippy::too_many_lines)]
    fn read(self, from: &mut impl NetworkReadExt) -> Result<NbtTag, ReadingError> {
        match self {
            Self::BlockPos => {
                let pos = BlockPos::from_i64(from.get_i64_be()?);
                Ok(NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]))
            }
            Self::Bool => Ok(NbtTag::Byte(i8::from(from.get_bool()?))),
            Self::String => Ok(NbtTag::String(from.get_str_bounded(MAX_STRING_LEN)?)),
            Self::ItemContainerContents => {
                let _guard = DepthGuard::enter()?;
                let raw_len = from.get_var_int()?.0;
                let len = usize::try_from(raw_len).map_err(|_| {
                    ReadingError::Message(format!("Negative container length: {raw_len}"))
                })?;
                if len > MAX_CONTAINER_SLOTS {
                    return Err(ReadingError::Message(format!(
                        "Container component has {len} slots, max is {MAX_CONTAINER_SLOTS}"
                    )));
                }
                let mut entries = Vec::new();
                for slot in 0..len {
                    let stack = ItemStackSerializer::read(from)?.to_stack();
                    if stack.is_empty() {
                        continue;
                    }
                    let mut item_nbt = NbtCompound::new();
                    stack.write_item_stack(&mut item_nbt);
                    let mut entry = NbtCompound::new();
                    entry.put_int("slot", slot as i32);
                    entry.put_compound("item", item_nbt);
                    entries.push(NbtTag::Compound(entry));
                }
                Ok(NbtTag::List(entries))
            }
            Self::PackageOrderData => {
                let _guard = DepthGuard::enter()?;
                let order_id = from.get_i32_be()?;
                let link_index = from.get_i32_be()?;
                let is_final_link = from.get_bool()?;
                let fragment_index = from.get_i32_be()?;
                let is_final = from.get_bool()?;
                let has_context = from.get_bool()?;
                let mut tag = NbtCompound::new();
                tag.put_int("order_id", order_id);
                tag.put_int("link_index", link_index);
                tag.put_bool("is_final_link", is_final_link);
                tag.put_int("fragment_index", fragment_index);
                tag.put_bool("is_final", is_final);
                if has_context {
                    tag.put_compound("order_context", read_order_with_crafts(from)?);
                }
                Ok(NbtTag::Compound(tag))
            }
            Self::PackageOrderContext => {
                let _guard = DepthGuard::enter()?;
                Ok(NbtTag::Compound(read_order_with_crafts(from)?))
            }
            Self::VarInt => Ok(NbtTag::Int(from.get_var_int()?.0)),
            Self::IntBe => Ok(NbtTag::Int(from.get_i32_be()?)),
            Self::Uuid => {
                let msb = from.get_i64_be()?;
                let lsb = from.get_i64_be()?;
                Ok(NbtTag::IntArray(vec![
                    (msb >> 32) as i32,
                    msb as i32,
                    (lsb >> 32) as i32,
                    lsb as i32,
                ]))
            }
            Self::GlobalPos => {
                let id = from.get_var_int()?.0;
                let pos = BlockPos::from_i64(from.get_i64_be()?);
                let mut tag = NbtCompound::new();
                tag.put_string("dim", dimension_name(id).to_owned());
                tag.put("pos", NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]));
                Ok(NbtTag::Compound(tag))
            }
            Self::Vec3i => {
                let x = from.get_i32_be()?;
                let y = from.get_i32_be()?;
                let z = from.get_i32_be()?;
                Ok(NbtTag::IntArray(vec![x, y, z]))
            }
            Self::ClickToLinkData => {
                let pos = BlockPos::from_i64(from.get_i64_be()?);
                let dim = from.get_str_bounded(MAX_STRING_LEN)?;
                let mut tag = NbtCompound::new();
                tag.put(
                    "selected_pos",
                    NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]),
                );
                tag.put_string("selected_dim", dim.into_string());
                Ok(NbtTag::Compound(tag))
            }
            Self::ToolboxInventory => {
                let _guard = DepthGuard::enter()?;
                let raw_map_len = from.get_var_int()?.0;
                let map_len = usize::try_from(raw_map_len).map_err(|_| {
                    ReadingError::Message(format!("Negative toolbox map length: {raw_map_len}"))
                })?;
                if map_len > MAX_TOOLBOX_SLOTS {
                    return Err(ReadingError::Message(format!(
                        "ToolboxInventory map has {map_len} entries, max is {MAX_TOOLBOX_SLOTS}"
                    )));
                }
                let mut items_map = NbtCompound::new();
                for _ in 0..map_len {
                    let slot = from.get_i32_be()?;
                    let stack = ItemStackSerializer::read(from)?.to_stack();
                    if (0..MAX_TOOLBOX_SLOTS as i32).contains(&slot) && !stack.is_empty() {
                        let mut stack_nbt = NbtCompound::new();
                        stack.write_item_stack(&mut stack_nbt);
                        items_map.put_compound(&slot.to_string(), stack_nbt);
                    }
                }
                let size = from.get_i32_be()?.clamp(0, MAX_TOOLBOX_SLOTS as i32);
                let raw_filters = from.get_var_int()?.0;
                let flen = usize::try_from(raw_filters).map_err(|_| {
                    ReadingError::Message(format!("Negative toolbox filters: {raw_filters}"))
                })?;
                if flen > MAX_TOOLBOX_FILTERS {
                    return Err(ReadingError::Message(format!(
                        "ToolboxInventory has {flen} filters, max is {MAX_TOOLBOX_FILTERS}"
                    )));
                }
                let mut filters = Vec::with_capacity(flen);
                for _ in 0..flen {
                    let stack = ItemStackSerializer::read(from)?.to_stack();
                    let mut stack_nbt = NbtCompound::new();
                    if !stack.is_empty() {
                        stack.write_item_stack(&mut stack_nbt);
                    }
                    filters.push(NbtTag::Compound(stack_nbt));
                }
                let mut slots_nbt = NbtCompound::new();
                slots_nbt.put_int("size", size);
                slots_nbt.put_compound("items", items_map);
                let mut out = NbtCompound::new();
                out.put_compound("items", slots_nbt);
                out.put_list("filters", filters);
                Ok(NbtTag::Compound(out))
            }
            Self::ClipboardContent => {
                let _guard = DepthGuard::enter()?;
                Ok(NbtTag::Compound(read_clipboard_content(from)?))
            }
            Self::SchematicannonOptions => {
                let replace_mode = from.get_i32_be()?;
                let skip_missing = from.get_bool()?;
                let replace_block_entities = from.get_bool()?;
                let mut tag = NbtCompound::new();
                tag.put_int("replace_mode", replace_mode);
                tag.put_bool("skip_missing", skip_missing);
                tag.put_bool("replace_block_entities", replace_block_entities);
                Ok(NbtTag::Compound(tag))
            }
            Self::Rotation => {
                let ord = from.get_var_int()?.0;
                let name = match ord {
                    1 => "clockwise_90",
                    2 => "180",
                    3 => "counterclockwise_90",
                    _ => "none",
                };
                Ok(NbtTag::String(name.into()))
            }
            Self::Mirror => {
                let ord = from.get_var_int()?.0;
                let name = match ord {
                    1 => "left_right",
                    2 => "front_back",
                    _ => "none",
                };
                Ok(NbtTag::String(name.into()))
            }
            Self::ConnectingFrom => {
                let pos = BlockPos::from_i64(from.get_i64_be()?);
                let axis = read_vec3_tag(from)?;
                let normal = read_vec3_tag(from)?;
                let end = read_vec3_tag(from)?;
                let mut tag = NbtCompound::new();
                tag.put("pos", NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]));
                tag.put("axis", axis);
                tag.put("normal", normal);
                tag.put("end", end);
                Ok(NbtTag::Compound(tag))
            }
            Self::BezierTrackPointLocation => {
                let pos = BlockPos::from_i64(from.get_i64_be()?);
                let segment = from.get_i32_be()?;
                let mut tag = NbtCompound::new();
                tag.put(
                    "curve_target",
                    NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]),
                );
                tag.put_int("segment", segment);
                Ok(NbtTag::Compound(tag))
            }
            Self::CompoundTag => {
                let tag = from
                    .get_nbt_with_version(&JavaMinecraftVersion::V_1_21)?
                    .unwrap_or_else(|| NbtTag::Compound(NbtCompound::new()));
                Ok(tag)
            }
        }
    }

    #[expect(clippy::too_many_lines)]
    fn write(self, value: &NbtTag, to: &mut impl NetworkWriteExt) -> Result<(), WritingError> {
        match self {
            Self::BlockPos => {
                let NbtTag::IntArray(coords) = value else {
                    return Err(not_a_block_position());
                };
                let [x, y, z] = coords[..] else {
                    return Err(not_a_block_position());
                };
                to.write_i64_be(BlockPos(Vector3::new(x, y, z)).as_long())
            }
            Self::Bool => match value {
                NbtTag::Byte(flag) => to.write_bool(*flag != 0),
                _ => Err(WritingError::Message(
                    "A boolean component holds a byte".into(),
                )),
            },
            Self::String => match value {
                NbtTag::String(text) => to.write_string(text),
                _ => Err(WritingError::Message(
                    "A string component holds a string".into(),
                )),
            },
            Self::ItemContainerContents => {
                let NbtTag::List(entries) = value else {
                    return Err(WritingError::Message(
                        "A container component holds a list of slots".into(),
                    ));
                };
                let mut slots: Vec<ItemStack> = Vec::new();
                for entry in entries {
                    let NbtTag::Compound(entry) = entry else {
                        continue;
                    };
                    let Some(slot) = entry
                        .get_int("slot")
                        .and_then(|slot| usize::try_from(slot).ok())
                    else {
                        continue;
                    };
                    if slot >= MAX_CONTAINER_SLOTS {
                        continue;
                    }
                    let Some(stack) = entry
                        .get_compound("item")
                        .and_then(ItemStack::read_item_stack)
                    else {
                        continue;
                    };
                    if stack.is_empty() {
                        continue;
                    }
                    if slot >= slots.len() {
                        slots.resize(slot + 1, ItemStack::EMPTY.clone());
                    }
                    slots[slot] = stack;
                }
                to.put_var_int(&VarInt::from(slots.len() as i32))?;
                for stack in &slots {
                    ItemStackSerializer(Cow::Borrowed(stack)).write(to)?;
                }
                Ok(())
            }
            Self::PackageOrderData => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "PackageOrderData component holds a compound".into(),
                    ));
                };
                to.write_i32_be(tag.get_int("order_id").unwrap_or(0))?;
                to.write_i32_be(tag.get_int("link_index").unwrap_or(0))?;
                to.write_bool(tag.get_bool("is_final_link").unwrap_or(false))?;
                to.write_i32_be(tag.get_int("fragment_index").unwrap_or(0))?;
                to.write_bool(tag.get_bool("is_final").unwrap_or(false))?;
                if let Some(ctx) = tag.get_compound("order_context") {
                    to.write_bool(true)?;
                    write_order_with_crafts(ctx, to)
                } else {
                    to.write_bool(false)
                }
            }
            Self::PackageOrderContext => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "PackageOrderContext component holds a compound".into(),
                    ));
                };
                write_order_with_crafts(tag, to)
            }
            Self::VarInt => match value {
                NbtTag::Int(n) => to.put_var_int(&VarInt(*n)),
                _ => Err(WritingError::Message(
                    "A varint component holds an int".into(),
                )),
            },
            Self::IntBe => match value {
                NbtTag::Int(n) => to.write_i32_be(*n),
                _ => Err(WritingError::Message(
                    "An int component holds an int".into(),
                )),
            },
            Self::Uuid => {
                let NbtTag::IntArray(words) = value else {
                    return Err(WritingError::Message(
                        "A UUID component holds [i32; 4]".into(),
                    ));
                };
                let [a, b, c, d] = words[..] else {
                    return Err(WritingError::Message(
                        "A UUID component holds [i32; 4]".into(),
                    ));
                };
                let msb = (i64::from(a) << 32) | (i64::from(b) & 0xFFFF_FFFF);
                let lsb = (i64::from(c) << 32) | (i64::from(d) & 0xFFFF_FFFF);
                to.write_i64_be(msb)?;
                to.write_i64_be(lsb)
            }
            Self::GlobalPos => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "A GlobalPos component holds a compound".into(),
                    ));
                };
                let pos = tag
                    .get_int_array("pos")
                    .filter(|coords| coords.len() == 3)
                    .ok_or_else(|| {
                        WritingError::Message("A GlobalPos component holds a pos".into())
                    })?;
                let [x, y, z] = pos[..] else {
                    return Err(WritingError::Message(
                        "A GlobalPos component holds a pos".into(),
                    ));
                };
                let id = dimension_id(tag.get_string("dim").unwrap_or("minecraft:overworld"));
                to.put_var_int(&VarInt(id))?;
                to.write_i64_be(BlockPos(Vector3::new(x, y, z)).as_long())
            }
            Self::Vec3i => {
                let NbtTag::IntArray(coords) = value else {
                    return Err(not_a_block_position());
                };
                let [x, y, z] = coords[..] else {
                    return Err(not_a_block_position());
                };
                to.write_i32_be(x)?;
                to.write_i32_be(y)?;
                to.write_i32_be(z)
            }
            Self::ClickToLinkData => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "ClickToLinkData component holds a compound".into(),
                    ));
                };
                let pos = tag
                    .get_int_array("selected_pos")
                    .and_then(|c| {
                        let [x, y, z] = c[..] else { return None };
                        Some(BlockPos(Vector3::new(x, y, z)))
                    })
                    .unwrap_or(BlockPos(Vector3::new(0, 0, 0)));
                let dim = tag
                    .get_string("selected_dim")
                    .unwrap_or("minecraft:overworld");
                to.write_i64_be(pos.as_long())?;
                to.write_string(dim)
            }
            Self::ToolboxInventory => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "ToolboxInventory component holds a compound".into(),
                    ));
                };
                let mut entries: Vec<(i32, ItemStack)> = Vec::new();
                let size =
                    tag.get_compound("items")
                        .map_or(MAX_TOOLBOX_SLOTS as i32, |slots_nbt| {
                            if let Some(items_map) = slots_nbt.get_compound("items") {
                                for (k, v) in &items_map.child_tags {
                                    if let Ok(slot) = k.parse::<i32>()
                                        && (0..MAX_TOOLBOX_SLOTS as i32).contains(&slot)
                                        && let NbtTag::Compound(stack_nbt) = v
                                        && let Some(stack) = ItemStack::read_item_stack(stack_nbt)
                                        && !stack.is_empty()
                                    {
                                        entries.push((slot, stack));
                                    }
                                }
                            }
                            slots_nbt
                                .get_int("size")
                                .unwrap_or(MAX_TOOLBOX_SLOTS as i32)
                                .clamp(0, MAX_TOOLBOX_SLOTS as i32)
                        });
                entries.sort_by_key(|(s, _)| *s);
                to.put_var_int(&VarInt::from(entries.len() as i32))?;
                for (slot, stack) in &entries {
                    to.write_i32_be(*slot)?;
                    ItemStackSerializer(Cow::Borrowed(stack)).write(to)?;
                }
                to.write_i32_be(size)?;
                let filters = tag.get_list("filters").unwrap_or(&[]);
                let flen = filters.len().min(MAX_TOOLBOX_FILTERS);
                to.put_var_int(&VarInt::from(flen as i32))?;
                for f in filters.iter().take(flen) {
                    let stack = f
                        .extract_compound()
                        .and_then(ItemStack::read_item_stack)
                        .unwrap_or_else(|| ItemStack::EMPTY.clone());
                    ItemStackSerializer(Cow::Borrowed(&stack)).write(to)?;
                }
                Ok(())
            }
            Self::ClipboardContent => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "ClipboardContent component holds a compound".into(),
                    ));
                };
                write_clipboard_content(tag, to)
            }
            Self::SchematicannonOptions => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "SchematicannonOptions component holds a compound".into(),
                    ));
                };
                to.write_i32_be(tag.get_int("replace_mode").unwrap_or(2))?;
                to.write_bool(tag.get_bool("skip_missing").unwrap_or(false))?;
                to.write_bool(tag.get_bool("replace_block_entities").unwrap_or(false))
            }
            Self::Rotation => {
                let ord = match value {
                    NbtTag::String(s) => match &**s {
                        "clockwise_90" => 1,
                        "180" | "clockwise_180" => 2,
                        "counterclockwise_90" => 3,
                        _ => 0,
                    },
                    _ => 0,
                };
                to.put_var_int(&VarInt(ord))
            }
            Self::Mirror => {
                let ord = match value {
                    NbtTag::String(s) => match &**s {
                        "left_right" => 1,
                        "front_back" => 2,
                        _ => 0,
                    },
                    _ => 0,
                };
                to.put_var_int(&VarInt(ord))
            }
            Self::ConnectingFrom => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "ConnectingFrom component holds a compound".into(),
                    ));
                };
                let pos = tag
                    .get_int_array("pos")
                    .and_then(|c| {
                        let [x, y, z] = c[..] else { return None };
                        Some(BlockPos(Vector3::new(x, y, z)))
                    })
                    .unwrap_or(BlockPos(Vector3::new(0, 0, 0)));
                to.write_i64_be(pos.as_long())?;
                for key in ["axis", "normal", "end"] {
                    let list = tag.get_list(key).unwrap_or(&[]);
                    for i in 0..3 {
                        let v = list.get(i).and_then(NbtTag::extract_double).unwrap_or(0.0);
                        to.write_f64_be(v)?;
                    }
                }
                Ok(())
            }
            Self::BezierTrackPointLocation => {
                let NbtTag::Compound(tag) = value else {
                    return Err(WritingError::Message(
                        "BezierTrackPointLocation component holds a compound".into(),
                    ));
                };
                let pos = tag
                    .get_int_array("curve_target")
                    .and_then(|c| {
                        let [x, y, z] = c[..] else { return None };
                        Some(BlockPos(Vector3::new(x, y, z)))
                    })
                    .unwrap_or(BlockPos(Vector3::new(0, 0, 0)));
                to.write_i64_be(pos.as_long())?;
                to.write_i32_be(tag.get_int("segment").unwrap_or(0))
            }
            Self::CompoundTag => to.write_nbt(value.clone()),
        }
    }
}

/// Reads Create's `ClipboardContent` (`ClipboardContent.STREAM_CODEC`) into its
/// Codec NBT representation `{ type, pages, read_only, previously_opened_page, copied_values? }`.
pub fn read_clipboard_content(from: &mut impl NetworkReadExt) -> Result<NbtCompound, ReadingError> {
    let type_ord = from.get_var_int()?.0;
    let type_str = match type_ord {
        1 => "written",
        2 => "editing",
        _ => "empty",
    };
    let raw_pages = from.get_var_int()?.0;
    let num_pages = usize::try_from(raw_pages)
        .map_err(|_| ReadingError::Message(format!("Negative clipboard pages: {raw_pages}")))?;
    if num_pages > MAX_CLIPBOARD_PAGES {
        return Err(ReadingError::Message(format!(
            "Clipboard has {num_pages} pages, max is {MAX_CLIPBOARD_PAGES}"
        )));
    }
    let mut pages_nbt = Vec::with_capacity(num_pages);
    for _ in 0..num_pages {
        let raw_entries = from.get_var_int()?.0;
        let num_entries = usize::try_from(raw_entries).map_err(|_| {
            ReadingError::Message(format!("Negative clipboard entries: {raw_entries}"))
        })?;
        if num_entries > MAX_CLIPBOARD_ENTRIES {
            return Err(ReadingError::Message(format!(
                "Clipboard page has {num_entries} entries, max is {MAX_CLIPBOARD_ENTRIES}"
            )));
        }
        let mut page = Vec::with_capacity(num_entries);
        for _ in 0..num_entries {
            let checked = from.get_bool()?;
            let text_tag = from
                .get_nbt_with_version(&JavaMinecraftVersion::V_1_21)?
                .unwrap_or_else(|| NbtTag::String("".into()));
            let icon = ItemStackSerializer::read(from)?.to_stack();
            let item_amount = from.get_i32_be()?;
            let mut entry = NbtCompound::new();
            entry.put_bool("checked", checked);
            entry.put("text", text_tag);
            if !icon.is_empty() {
                let mut icon_nbt = NbtCompound::new();
                icon.write_item_stack(&mut icon_nbt);
                entry.put_compound("icon", icon_nbt);
            }
            entry.put_int("item_amount", item_amount);
            page.push(NbtTag::Compound(entry));
        }
        pages_nbt.push(NbtTag::List(page));
    }
    let read_only = from.get_bool()?;
    let prev_page = from.get_var_int()?.0.max(0);
    let has_copied = from.get_bool()?;
    let copied = if has_copied {
        match from.get_nbt_with_version(&JavaMinecraftVersion::V_1_21)? {
            Some(NbtTag::Compound(c)) => Some(c),
            _ => None,
        }
    } else {
        None
    };

    let mut out = NbtCompound::new();
    out.put_string("type", type_str.to_owned());
    out.put_list("pages", pages_nbt);
    out.put_bool("read_only", read_only);
    out.put_int("previously_opened_page", prev_page);
    if let Some(c) = copied {
        out.put_compound("copied_values", c);
    }
    Ok(out)
}

/// Writes Create's `ClipboardContent` from its Codec NBT representation.
pub fn write_clipboard_content(
    tag: &NbtCompound,
    to: &mut impl NetworkWriteExt,
) -> Result<(), WritingError> {
    let type_ord = match tag.get_string("type").unwrap_or("empty") {
        "written" => 1,
        "editing" => 2,
        _ => 0,
    };
    to.put_var_int(&VarInt(type_ord))?;
    let pages = tag.get_list("pages").unwrap_or(&[]);
    let num_pages = pages.len().min(MAX_CLIPBOARD_PAGES);
    to.put_var_int(&VarInt::from(num_pages as i32))?;
    for page_tag in pages.iter().take(num_pages) {
        let entries = match page_tag {
            NbtTag::List(list) => list.as_slice(),
            _ => &[],
        };
        let num_entries = entries.len().min(MAX_CLIPBOARD_ENTRIES);
        to.put_var_int(&VarInt::from(num_entries as i32))?;
        for entry_tag in entries.iter().take(num_entries) {
            let NbtTag::Compound(entry) = entry_tag else {
                to.write_bool(false)?;
                to.write_nbt(NbtTag::String("".into()))?;
                ItemStackSerializer(Cow::Borrowed(ItemStack::EMPTY)).write(to)?;
                to.write_i32_be(0)?;
                continue;
            };
            to.write_bool(entry.get_bool("checked").unwrap_or(false))?;
            let text_tag = entry
                .get("text")
                .cloned()
                .unwrap_or_else(|| NbtTag::String("".into()));
            to.write_nbt(text_tag)?;
            let icon = entry
                .get_compound("icon")
                .and_then(ItemStack::read_item_stack)
                .unwrap_or_else(|| ItemStack::EMPTY.clone());
            ItemStackSerializer(Cow::Borrowed(&icon)).write(to)?;
            to.write_i32_be(entry.get_int("item_amount").unwrap_or(0))?;
        }
    }
    to.write_bool(tag.get_bool("read_only").unwrap_or(false))?;
    to.put_var_int(&VarInt(
        tag.get_int("previously_opened_page").unwrap_or(0).max(0),
    ))?;
    if let Some(copied) = tag.get_compound("copied_values") {
        to.write_bool(true)?;
        to.write_nbt(NbtTag::Compound(copied.clone()))
    } else {
        to.write_bool(false)
    }
}

/// Reads Create's `PackageOrder` (`VarInt(len)` + `BigItemStack`s) into its
/// Codec NBT form `{ entries: [{ item_stack, count }] }`.
pub fn read_package_order(from: &mut impl NetworkReadExt) -> Result<NbtCompound, ReadingError> {
    let raw_len = from.get_var_int()?.0;
    let len = usize::try_from(raw_len)
        .map_err(|_| ReadingError::Message(format!("Negative order length: {raw_len}")))?;
    if len > MAX_ORDER_ENTRIES {
        return Err(ReadingError::Message(format!(
            "PackageOrder has {len} entries, max is {MAX_ORDER_ENTRIES}"
        )));
    }
    let mut entries = Vec::with_capacity(len);
    for _ in 0..len {
        let stack = ItemStackSerializer::read(from)?.to_stack();
        let count = from.get_var_int()?.0.max(0);
        let mut item_nbt = NbtCompound::new();
        if !stack.is_empty() {
            stack.write_item_stack(&mut item_nbt);
        }
        let mut entry = NbtCompound::new();
        entry.put_compound("item_stack", item_nbt);
        entry.put_int("count", count);
        entries.push(NbtTag::Compound(entry));
    }
    let mut out = NbtCompound::new();
    out.put_list("entries", entries);
    Ok(out)
}

/// Writes Create's `PackageOrder` from its Codec NBT form `{ entries: [...] }`.
pub fn write_package_order(
    tag: &NbtCompound,
    to: &mut impl NetworkWriteExt,
) -> Result<(), WritingError> {
    let list = tag.get_list("entries").unwrap_or(&[]);
    let len = list.len().min(MAX_ORDER_ENTRIES);
    to.put_var_int(&VarInt::from(len as i32))?;
    for entry in list.iter().take(len) {
        let (stack, count) = match entry {
            NbtTag::Compound(c) => (
                c.get_compound("item_stack")
                    .and_then(ItemStack::read_item_stack)
                    .unwrap_or_else(|| ItemStack::EMPTY.clone()),
                c.get_int("count").unwrap_or(0).max(0),
            ),
            _ => (ItemStack::EMPTY.clone(), 0),
        };
        ItemStackSerializer(Cow::Borrowed(&stack)).write(to)?;
        to.put_var_int(&VarInt(count))?;
    }
    Ok(())
}

/// Reads Create's `PackageOrderWithCrafts` into its Codec NBT form
/// `{ ordered_stacks, ordered_crafts }`.
pub fn read_order_with_crafts(from: &mut impl NetworkReadExt) -> Result<NbtCompound, ReadingError> {
    let ordered_stacks = read_package_order(from)?;
    let raw_crafts = from.get_var_int()?.0;
    let crafts_len = usize::try_from(raw_crafts)
        .map_err(|_| ReadingError::Message(format!("Negative crafts length: {raw_crafts}")))?;
    if crafts_len > MAX_CRAFT_ENTRIES {
        return Err(ReadingError::Message(format!(
            "PackageOrderWithCrafts has {crafts_len} crafts, max is {MAX_CRAFT_ENTRIES}"
        )));
    }
    let mut crafts = Vec::with_capacity(crafts_len);
    for _ in 0..crafts_len {
        let pattern = read_package_order(from)?;
        let count = from.get_var_int()?.0.max(0);
        let mut craft = NbtCompound::new();
        craft.put_compound("pattern", pattern);
        craft.put_int("count", count);
        crafts.push(NbtTag::Compound(craft));
    }
    let mut out = NbtCompound::new();
    out.put_compound("ordered_stacks", ordered_stacks);
    out.put_list("ordered_crafts", crafts);
    Ok(out)
}

/// Writes Create's `PackageOrderWithCrafts` from its Codec NBT form.
pub fn write_order_with_crafts(
    tag: &NbtCompound,
    to: &mut impl NetworkWriteExt,
) -> Result<(), WritingError> {
    if let Some(ordered_stacks) = tag.get_compound("ordered_stacks") {
        write_package_order(ordered_stacks, to)?;
    } else {
        to.put_var_int(&VarInt(0))?;
    }
    let crafts = tag.get_list("ordered_crafts").unwrap_or(&[]);
    let len = crafts.len().min(MAX_CRAFT_ENTRIES);
    to.put_var_int(&VarInt::from(len as i32))?;
    for craft in crafts.iter().take(len) {
        if let NbtTag::Compound(c) = craft {
            if let Some(pattern) = c.get_compound("pattern") {
                write_package_order(pattern, to)?;
            } else {
                to.put_var_int(&VarInt(0))?;
            }
            to.put_var_int(&VarInt(c.get_int("count").unwrap_or(0).max(0)))?;
        } else {
            to.put_var_int(&VarInt(0))?;
            to.put_var_int(&VarInt(0))?;
        }
    }
    Ok(())
}

fn read_vec3_tag(from: &mut impl NetworkReadExt) -> Result<NbtTag, ReadingError> {
    Ok(NbtTag::List(vec![
        NbtTag::Double(from.get_f64_be()?),
        NbtTag::Double(from.get_f64_be()?),
        NbtTag::Double(from.get_f64_be()?),
    ]))
}

fn not_a_block_position() -> WritingError {
    WritingError::Message("A block position component holds [x, y, z]".into())
}

static CODECS: OnceLock<RwLock<Vec<(&'static str, ModdedComponentCodec)>>> = OnceLock::new();

/// Registers how the data component type `name` (`create:belt_first_shaft`)
/// travels; a later registration for the same name replaces the earlier one.
pub fn register_modded_component(name: &'static str, codec: ModdedComponentCodec) {
    let mut codecs = CODECS
        .get_or_init(|| RwLock::new(Vec::new()))
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    codecs.retain(|(known, _)| *known != name);
    codecs.push((name, codec));
}

fn lookup(name: &str) -> Option<ModdedComponentCodec> {
    let codecs = CODECS
        .get()?
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    codecs
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, codec)| *codec)
}

/// The name of the `minecraft:dimension` entry with the synced id `id`, as
/// vanilla's three levels are registered.
const fn dimension_name(id: i32) -> &'static str {
    match id {
        1 => "minecraft:the_nether",
        2 => "minecraft:the_end",
        _ => "minecraft:overworld",
    }
}

/// The synced `minecraft:dimension` id of the level `name`.
fn dimension_id(name: &str) -> i32 {
    match name {
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => 0,
    }
}

pub(crate) fn read(name: &str, from: &mut impl NetworkReadExt) -> Result<NbtTag, ReadingError> {
    let codec = lookup(name).ok_or_else(|| {
        ReadingError::Message(format!("No codec for the mod's data component {name}"))
    })?;
    codec.read(from)
}

pub(crate) fn write(
    name: &str,
    value: &NbtTag,
    to: &mut impl NetworkWriteExt,
) -> Result<(), WritingError> {
    let codec = lookup(name).ok_or_else(|| {
        WritingError::Message(format!("No codec for the mod's data component {name}"))
    })?;
    codec.write(value, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_pos_tag(x: i32, y: i32, z: i32) -> NbtTag {
        NbtTag::IntArray(vec![x, y, z])
    }

    #[test]
    fn a_block_position_travels_as_the_packed_long() {
        let mut written = Vec::new();
        ModdedComponentCodec::BlockPos
            .write(&block_pos_tag(-50, 150, -318), &mut written)
            .unwrap();
        // What `BlockPos.STREAM_CODEC` writes: x in bits 38..63, z in 12..37, y in 0..11.
        let packed = i64::from_be_bytes(written.as_slice().try_into().unwrap());
        assert_eq!(packed & 0xFFF, 150);
        assert_eq!((packed >> 12) & 0x3FF_FFFF, i64::from(-318) & 0x3FF_FFFF);
        assert_eq!((packed >> 38) & 0x3FF_FFFF, i64::from(-50) & 0x3FF_FFFF);

        let mut bytes = written.as_slice();
        assert_eq!(
            ModdedComponentCodec::BlockPos.read(&mut bytes).unwrap(),
            block_pos_tag(-50, 150, -318)
        );
    }

    #[test]
    fn a_block_position_component_refuses_other_values() {
        let error = ModdedComponentCodec::BlockPos
            .write(&NbtTag::Int(1), &mut Vec::new())
            .unwrap_err();
        assert!(error.to_string().contains("[x, y, z]"));
    }

    #[test]
    fn an_unregistered_type_has_no_codec() {
        assert!(lookup("create:never_registered").is_none());
        let error = read("create:never_registered", &mut &[0u8; 8][..]).unwrap_err();
        assert!(error.to_string().contains("create:never_registered"));
    }

    #[test]
    fn a_mods_component_travels_in_an_item_stack_as_vanilla_writes_it() {
        use crate::VarInt;
        use crate::codec::item_stack_seralizer::ItemStackSerializer;
        use pumpkin_data::item::Item;
        use pumpkin_data::item_stack::ItemStack;
        use pumpkin_util::version::JavaMinecraftVersion;
        use std::borrow::Cow;

        // The one profile this test binary installs: `test:first_shaft` has the client's id 3.
        pumpkin_data::mods::install(pumpkin_data::mods::Modded {
            data_component_types: pumpkin_data::mods::DataComponentTypes {
                by_id: vec![None, None, None, Some("test:first_shaft")],
                by_name: std::collections::HashMap::from([("test:first_shaft", 3)]),
            },
            ..Default::default()
        })
        .ok();
        register_modded_component("test:first_shaft", ModdedComponentCodec::BlockPos);

        let mut belt = ItemStack::new(3, &Item::COBBLESTONE);
        belt.set_modded_component(3, NbtTag::IntArray(vec![-50, 150, -318]));
        let mut bytes = Vec::new();
        ItemStackSerializer(Cow::Borrowed(&belt))
            .write(&mut bytes)
            .unwrap();

        // count, item, one component set and none removed, then the component:
        // its type's id and what `BlockPos.asLong` gives for (-50, 150, -318).
        let mut expected = Vec::new();
        expected.put_var_int(&VarInt(3)).unwrap();
        expected
            .put_var_int(&VarInt(i32::from(Item::COBBLESTONE.id)))
            .unwrap();
        expected.put_var_int(&VarInt(1)).unwrap();
        expected.put_var_int(&VarInt(0)).unwrap();
        expected.put_var_int(&VarInt(3)).unwrap();
        let packed = (i64::from(-50) & 0x3FF_FFFF) << 38
            | (i64::from(-318) & 0x3FF_FFFF) << 12
            | i64::from(150) & 0xFFF;
        expected.write_i64_be(packed).unwrap();
        assert_eq!(bytes, expected);

        let read = ItemStackSerializer::read(&mut bytes.as_slice()).unwrap();
        assert!(read.to_stack().are_equal(&belt));

        let mut length_prefixed = Vec::new();
        ItemStackSerializer(Cow::Borrowed(&belt))
            .write_length_prefixed_with_version(&mut length_prefixed, &JavaMinecraftVersion::V_1_21)
            .unwrap();
        let read =
            ItemStackSerializer::read_length_prefixed_optional(&mut length_prefixed.as_slice())
                .unwrap();
        assert!(read.to_stack().are_equal(&belt));
    }

    #[test]
    fn a_boolean_component_travels_as_a_single_byte() {
        let mut written = Vec::new();
        ModdedComponentCodec::Bool
            .write(&NbtTag::Byte(1), &mut written)
            .unwrap();
        assert_eq!(written, vec![1]);
        assert_eq!(
            ModdedComponentCodec::Bool
                .read(&mut written.as_slice())
                .unwrap(),
            NbtTag::Byte(1)
        );
        assert!(
            ModdedComponentCodec::Bool
                .write(&NbtTag::Int(1), &mut Vec::new())
                .is_err()
        );
    }

    #[test]
    fn a_string_component_travels_as_varint_utf8() {
        let mut written = Vec::new();
        ModdedComponentCodec::String
            .write(&NbtTag::String("base-1".into()), &mut written)
            .unwrap();
        let mut expected = Vec::new();
        expected.put_var_int(&VarInt(6)).unwrap();
        expected.extend_from_slice(b"base-1");
        assert_eq!(written, expected);
        assert_eq!(
            ModdedComponentCodec::String
                .read(&mut written.as_slice())
                .unwrap(),
            NbtTag::String("base-1".into())
        );
        assert!(
            ModdedComponentCodec::String
                .write(&NbtTag::Int(1), &mut Vec::new())
                .is_err()
        );
    }

    #[test]
    fn a_container_component_travels_as_optional_stacks_and_bounds_slot_count() {
        use pumpkin_data::item::Item;

        let mut item = NbtCompound::new();
        ItemStack::new(2, &Item::IRON_INGOT).write_item_stack(&mut item);
        let mut slot2 = NbtCompound::new();
        slot2.put_int("slot", 2);
        slot2.put_compound("item", item);
        let list = NbtTag::List(vec![NbtTag::Compound(slot2)]);

        let mut written = Vec::new();
        ModdedComponentCodec::ItemContainerContents
            .write(&list, &mut written)
            .unwrap();

        // len=3, slot 0 empty (VarInt 0), slot 1 empty (VarInt 0), slot 2 = 2x iron_ingot (0 added, 0 removed).
        let mut expected = Vec::new();
        expected.put_var_int(&VarInt(3)).unwrap();
        expected.put_var_int(&VarInt(0)).unwrap();
        expected.put_var_int(&VarInt(0)).unwrap();
        expected.put_var_int(&VarInt(2)).unwrap();
        expected
            .put_var_int(&VarInt(i32::from(Item::IRON_INGOT.id)))
            .unwrap();
        expected.put_var_int(&VarInt(0)).unwrap();
        expected.put_var_int(&VarInt(0)).unwrap();
        assert_eq!(written, expected);

        let decoded = ModdedComponentCodec::ItemContainerContents
            .read(&mut written.as_slice())
            .unwrap();
        let NbtTag::List(entries) = decoded else {
            panic!("expected list");
        };
        assert_eq!(entries.len(), 1);
        let NbtTag::Compound(entry) = &entries[0] else {
            panic!("expected compound");
        };
        assert_eq!(entry.get_int("slot"), Some(2));
        let stack = ItemStack::read_item_stack(entry.get_compound("item").unwrap()).unwrap();
        assert_eq!(stack.item.id, Item::IRON_INGOT.id);
        assert_eq!(stack.item_count, 2);

        // Over 256 slots is refused before allocating.
        let mut huge = Vec::new();
        huge.put_var_int(&VarInt(257)).unwrap();
        assert!(
            ModdedComponentCodec::ItemContainerContents
                .read(&mut huge.as_slice())
                .is_err()
        );
    }

    #[test]
    fn package_order_data_round_trips_with_order_context_and_matches_wire_layout() {
        use pumpkin_data::item::Item;

        let mut stack_nbt = NbtCompound::new();
        ItemStack::new(1, &Item::DIAMOND).write_item_stack(&mut stack_nbt);
        let mut entry = NbtCompound::new();
        entry.put_compound("item_stack", stack_nbt);
        entry.put_int("count", 150);

        let mut ordered_stacks = NbtCompound::new();
        ordered_stacks.put_list("entries", vec![NbtTag::Compound(entry)]);
        let mut ctx = NbtCompound::new();
        ctx.put_compound("ordered_stacks", ordered_stacks);
        ctx.put_list("ordered_crafts", Vec::new());

        let mut data = NbtCompound::new();
        data.put_int("order_id", 42);
        data.put_int("link_index", 1);
        data.put_bool("is_final_link", true);
        data.put_int("fragment_index", 0);
        data.put_bool("is_final", false);
        data.put_compound("order_context", ctx);

        let mut written = Vec::new();
        ModdedComponentCodec::PackageOrderData
            .write(&NbtTag::Compound(data), &mut written)
            .unwrap();

        // Check header bytes: 4B BE order_id=42, 4B BE link_index=1, 1B true, 4B BE frag=0, 1B false, 1B has_ctx=true.
        assert_eq!(&written[0..4], &42i32.to_be_bytes());
        assert_eq!(&written[4..8], &1i32.to_be_bytes());
        assert_eq!(written[8], 1);
        assert_eq!(&written[9..13], &0i32.to_be_bytes());
        assert_eq!(written[13], 0);
        assert_eq!(written[14], 1);

        let decoded = ModdedComponentCodec::PackageOrderData
            .read(&mut written.as_slice())
            .unwrap();
        let NbtTag::Compound(decoded) = decoded else {
            panic!("expected compound");
        };
        assert_eq!(decoded.get_int("order_id"), Some(42));
        assert_eq!(decoded.get_int("link_index"), Some(1));
        assert_eq!(decoded.get_bool("is_final_link"), Some(true));
        assert_eq!(decoded.get_int("fragment_index"), Some(0));
        assert_eq!(decoded.get_bool("is_final"), Some(false));
        let ctx = decoded.get_compound("order_context").unwrap();
        let entries = ctx
            .get_compound("ordered_stacks")
            .unwrap()
            .get_list("entries")
            .unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn block_entity_data_uses_vanilla_1_21_1_unnamed_compound_without_type_prefix() {
        use crate::codec::data_component::DataComponentCodec;
        use pumpkin_data::data_component_impl::BlockEntityDataImpl;

        let mut nbt = NbtCompound::new();
        nbt.put_string("id", "create:packager_link".to_owned());
        let mut written = Vec::new();
        BlockEntityDataImpl { nbt: nbt.clone() }
            .serialize(&mut written)
            .unwrap();
        // First byte MUST be TAG_Compound (0x0A), not a leading VarInt(0).
        assert_eq!(written[0], 0x0A);
        let decoded = BlockEntityDataImpl::deserialize(&mut written.as_slice()).unwrap();
        assert_eq!(decoded.nbt.get_string("id"), Some("create:packager_link"));
    }

    #[test]
    fn utility_and_train_modded_components_round_trip_with_wire_layouts() {
        use pumpkin_data::item::Item;

        // VarInt & IntBe
        let mut buf = Vec::new();
        ModdedComponentCodec::VarInt
            .write(&NbtTag::Int(900), &mut buf)
            .unwrap();
        assert_eq!(
            ModdedComponentCodec::VarInt
                .read(&mut buf.as_slice())
                .unwrap(),
            NbtTag::Int(900)
        );

        // ClickToLinkData
        let mut link = NbtCompound::new();
        link.put("selected_pos", NbtTag::IntArray(vec![10, 64, -20]));
        link.put_string("selected_dim", "minecraft:overworld".to_owned());
        buf.clear();
        ModdedComponentCodec::ClickToLinkData
            .write(&NbtTag::Compound(link), &mut buf)
            .unwrap();
        let NbtTag::Compound(dec) = ModdedComponentCodec::ClickToLinkData
            .read(&mut buf.as_slice())
            .unwrap()
        else {
            panic!("expected compound");
        };
        assert_eq!(dec.get_int_array("selected_pos"), Some(&[10, 64, -20][..]));
        assert_eq!(dec.get_string("selected_dim"), Some("minecraft:overworld"));

        // ClipboardContent
        let mut entry = NbtCompound::new();
        entry.put_bool("checked", true);
        entry.put("text", NbtTag::String("build tracks".into()));
        let mut icon = NbtCompound::new();
        ItemStack::new(1, &Item::IRON_INGOT).write_item_stack(&mut icon);
        entry.put_compound("icon", icon);
        entry.put_int("item_amount", 12);
        let mut clip = NbtCompound::new();
        clip.put_string("type", "written".to_owned());
        clip.put_list("pages", vec![NbtTag::List(vec![NbtTag::Compound(entry)])]);
        clip.put_bool("read_only", false);
        clip.put_int("previously_opened_page", 0);
        buf.clear();
        ModdedComponentCodec::ClipboardContent
            .write(&NbtTag::Compound(clip), &mut buf)
            .unwrap();
        let NbtTag::Compound(dec) = ModdedComponentCodec::ClipboardContent
            .read(&mut buf.as_slice())
            .unwrap()
        else {
            panic!("expected compound");
        };
        assert_eq!(dec.get_string("type"), Some("written"));
        assert_eq!(dec.get_list("pages").unwrap().len(), 1);

        // BezierTrackPointLocation (i64 pos + BE i32 segment)
        let mut bez = NbtCompound::new();
        bez.put("curve_target", NbtTag::IntArray(vec![1, 2, 3]));
        bez.put_int("segment", 7);
        buf.clear();
        ModdedComponentCodec::BezierTrackPointLocation
            .write(&NbtTag::Compound(bez), &mut buf)
            .unwrap();
        assert_eq!(buf.len(), 12);
        assert_eq!(&buf[8..12], &7i32.to_be_bytes());
        let NbtTag::Compound(dec) = ModdedComponentCodec::BezierTrackPointLocation
            .read(&mut buf.as_slice())
            .unwrap()
        else {
            panic!("expected compound");
        };
        assert_eq!(dec.get_int("segment"), Some(7));
    }
}
