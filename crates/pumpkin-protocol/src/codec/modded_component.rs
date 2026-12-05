//! The data components of the types a mod adds to the client's registry.
//!
//! A stack keeps their values as NBT (`ItemStack::modded`); a mod tells the
//! server here which of the codecs below each type it wants passed along uses.

use std::sync::{OnceLock, RwLock};

use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::ser::{NetworkReadExt, NetworkWriteExt, ReadingError, WritingError};

/// How the value of one of a mod's data component types is read from and
/// written to an item stack. The NBT it is kept as is the codec's own.
#[derive(Clone, Copy)]
pub enum ModdedComponentCodec {
    /// `BlockPos.CODEC` with `BlockPos.STREAM_CODEC`: `[x, y, z]` as NBT, a
    /// packed long on the wire.
    BlockPos,
}

impl ModdedComponentCodec {
    fn read(self, from: &mut impl NetworkReadExt) -> Result<NbtTag, ReadingError> {
        match self {
            Self::BlockPos => {
                let pos = BlockPos::from_i64(from.get_i64_be()?);
                Ok(NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]))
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
}
