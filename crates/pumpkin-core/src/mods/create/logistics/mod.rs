//! Create's item logistics: depots, chutes, funnels and vaults move stacks
//! between inventories and belts. `C:` is `com.simibubi.create.content.logistics`.

pub mod chute;
pub mod depot;
pub mod filter;
pub mod funnel;
pub mod inventory;
pub mod package;
pub mod storage;
pub mod vault;

use std::sync::Arc;

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;

/// Creates a logistics block entity of type `kind` at `position`.
#[must_use]
pub(crate) fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        depot::DEPOT => Some(Arc::new(depot::DepotBlockEntity::new(position))),
        chute::CHUTE => Some(Arc::new(chute::ChuteBlockEntity::new(position, false))),
        chute::SMART_CHUTE => Some(Arc::new(chute::ChuteBlockEntity::new(position, true))),
        funnel::FUNNEL_BE => Some(Arc::new(funnel::FunnelBlockEntity::new(position))),
        vault::ITEM_VAULT => Some(Arc::new(vault::ItemVaultBlockEntity::new(position))),
        storage::CREATIVE_CRATE => Some(Arc::new(storage::CreativeCrateBlockEntity::new(position))),
        storage::ITEM_HATCH => Some(Arc::new(storage::ItemHatchBlockEntity::new(position))),
        _ => None,
    }
}

/// Loads a logistics block entity of type `kind` from `nbt` at `position`.
#[must_use]
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        depot::DEPOT => Some(Arc::new(depot::DepotBlockEntity::from_nbt(nbt, position))),
        chute::CHUTE => Some(Arc::new(chute::ChuteBlockEntity::read(
            nbt, position, false,
        ))),
        chute::SMART_CHUTE => Some(Arc::new(chute::ChuteBlockEntity::read(nbt, position, true))),
        funnel::FUNNEL_BE => Some(Arc::new(funnel::FunnelBlockEntity::read(nbt, position))),
        vault::ITEM_VAULT => Some(Arc::new(vault::ItemVaultBlockEntity::read(nbt, position))),
        storage::CREATIVE_CRATE => Some(Arc::new(storage::CreativeCrateBlockEntity::read(
            nbt, position,
        ))),
        storage::ITEM_HATCH => Some(Arc::new(storage::ItemHatchBlockEntity::read(nbt, position))),
        _ => None,
    }
}
