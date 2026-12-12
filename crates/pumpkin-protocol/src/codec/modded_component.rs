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
}

impl ModdedComponentCodec {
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
        }
    }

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
        }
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
}
