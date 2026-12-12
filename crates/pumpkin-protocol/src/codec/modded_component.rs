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
        }
    }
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
}
