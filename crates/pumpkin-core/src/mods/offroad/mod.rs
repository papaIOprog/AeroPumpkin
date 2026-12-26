//! Pumpkin's port of Offroad, Create: Aeronautics' third mod.
//!
//! Its borehead bearing turns a contraption of rock cutting wheels that
//! mines whatever the wheels roll over into the contraption's own storage,
//! and its wheel mounts put tires on a sub-level. Its one packet
//! (`VeilPacketManager.create("offroad", "0.1")`) is the borehead's mining
//! progress. `O:` is `dev.ryanhcode.offroad`.

pub mod borehead;
pub mod rock_cutting_wheel;
pub mod wheel_mount;

/// The blocks and their block entity types, as the clients name them.
pub const BOREHEAD_BEARING: &str = "offroad:borehead_bearing";
pub const ROCK_CUTTING_WHEEL: &str = "offroad:rockcutting_wheel";
pub const WHEEL_MOUNT: &str = "offroad:wheel_mount";
/// The contraption's type and entity, as the clients name them.
pub const BOREHEAD_CONTRAPTION_TYPE: &str = "offroad:borehead_contraption";
pub const BOREHEAD_CONTRAPTION_ENTITY: &str = "offroad:borehead_contraption_entity";
/// `O:ClientboundMultiMiningSync`.
pub const BOREHEAD_SYNC_BLOCKS: &str = "offroad:borehead_sync_blocks";

/// Registers the behaviours of Offroad's blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(borehead::BoreheadBearingBlock);
    blocks.register(rock_cutting_wheel::RockCuttingWheelBlock);
    blocks.register(wheel_mount::WheelMountBlock);
}

/// The block entity of the mod's type `kind` (`namespace:path`) whose
/// logic Pumpkin runs, as a new one at `position`; `None` for any other.
pub(crate) fn create_block_entity(
    kind: &str,
    position: pumpkin_util::math::position::BlockPos,
) -> Option<std::sync::Arc<dyn crate::block::entities::BlockEntity>> {
    match kind {
        BOREHEAD_BEARING => Some(std::sync::Arc::new(
            borehead::BoreheadBearingBlockEntity::new(position),
        )),
        ROCK_CUTTING_WHEEL => Some(std::sync::Arc::new(
            rock_cutting_wheel::RockCuttingWheelBlockEntity::new(position),
        )),
        WHEEL_MOUNT => Some(std::sync::Arc::new(
            wheel_mount::WheelMountBlockEntity::new(position),
        )),
        _ => None,
    }
}

/// The same from the NBT a chunk or a move kept of it.
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &pumpkin_nbt::compound::NbtCompound,
    position: pumpkin_util::math::position::BlockPos,
) -> Option<std::sync::Arc<dyn crate::block::entities::BlockEntity>> {
    match kind {
        BOREHEAD_BEARING => Some(std::sync::Arc::new(
            borehead::BoreheadBearingBlockEntity::read(nbt, position),
        )),
        ROCK_CUTTING_WHEEL => Some(std::sync::Arc::new(
            <rock_cutting_wheel::RockCuttingWheelBlockEntity as crate::block::entities::BlockEntity>::from_nbt(
                nbt, position,
            ),
        )),
        WHEEL_MOUNT => Some(std::sync::Arc::new(
            <wheel_mount::WheelMountBlockEntity as crate::block::entities::BlockEntity>::from_nbt(
                nbt, position,
            ),
        )),
        _ => None,
    }
}
