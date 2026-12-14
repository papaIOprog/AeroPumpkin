//! Create's item logistics: depots, chutes, funnels, vaults, packagers,
//! frogports, stock links and stock tickers.
//!
//! `C:` is `com.simibubi.create.content.logistics`.

pub mod chute;
pub mod depot;
pub mod ejector;
pub mod factory_panel;
pub mod filter;
pub mod frogport;
pub mod funnel;
pub mod inventory;
pub mod package;
pub mod packager;
pub mod postbox;
pub mod redstone_requester;
pub mod stock_link;
pub mod stock_ticker;
pub mod storage;
pub mod table_cloth;
pub mod tunnel;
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
        ejector::WEIGHTED_EJECTOR => Some(Arc::new(ejector::EjectorBlockEntity::new(position))),
        tunnel::ANDESITE_TUNNEL => Some(Arc::new(tunnel::TunnelBlockEntity::new(position, false))),
        tunnel::BRASS_TUNNEL => Some(Arc::new(tunnel::TunnelBlockEntity::new(position, true))),
        table_cloth::TABLE_CLOTH_BE => {
            Some(Arc::new(table_cloth::TableClothBlockEntity::new(position)))
        }
        postbox::PACKAGE_POSTBOX => Some(Arc::new(postbox::PostboxBlockEntity::new(position))),
        redstone_requester::REDSTONE_REQUESTER => Some(Arc::new(
            redstone_requester::RedstoneRequesterBlockEntity::new(position),
        )),
        factory_panel::FACTORY_PANEL_BE => Some(Arc::new(
            factory_panel::FactoryPanelBlockEntity::new(position),
        )),
        chute::CHUTE => Some(Arc::new(chute::ChuteBlockEntity::new(position, false))),
        chute::SMART_CHUTE => Some(Arc::new(chute::ChuteBlockEntity::new(position, true))),
        funnel::FUNNEL_BE => Some(Arc::new(funnel::FunnelBlockEntity::new(position))),
        vault::ITEM_VAULT => Some(Arc::new(vault::ItemVaultBlockEntity::new(position))),
        storage::CREATIVE_CRATE => Some(Arc::new(storage::CreativeCrateBlockEntity::new(position))),
        storage::ITEM_HATCH => Some(Arc::new(storage::ItemHatchBlockEntity::new(position))),
        frogport::PACKAGE_FROGPORT => Some(Arc::new(frogport::FrogportBlockEntity::new(position))),
        packager::PACKAGER => Some(Arc::new(packager::PackagerBlockEntity::new(
            position, false,
        ))),
        packager::REPACKAGER => Some(Arc::new(packager::PackagerBlockEntity::new(position, true))),
        stock_link::PACKAGER_LINK_BE => {
            Some(Arc::new(stock_link::PackagerLinkBlockEntity::new(position)))
        }
        stock_ticker::STOCK_TICKER => Some(Arc::new(stock_ticker::StockTickerBlockEntity::new(
            position,
        ))),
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
        ejector::WEIGHTED_EJECTOR => {
            Some(Arc::new(ejector::EjectorBlockEntity::read(nbt, position)))
        }
        tunnel::ANDESITE_TUNNEL => Some(Arc::new(tunnel::TunnelBlockEntity::read(
            nbt, position, false,
        ))),
        tunnel::BRASS_TUNNEL => Some(Arc::new(tunnel::TunnelBlockEntity::read(
            nbt, position, true,
        ))),
        table_cloth::TABLE_CLOTH_BE => Some(Arc::new(table_cloth::TableClothBlockEntity::read(
            nbt, position,
        ))),
        postbox::PACKAGE_POSTBOX => {
            Some(Arc::new(postbox::PostboxBlockEntity::read(nbt, position)))
        }
        redstone_requester::REDSTONE_REQUESTER => Some(Arc::new(
            redstone_requester::RedstoneRequesterBlockEntity::read(nbt, position),
        )),
        factory_panel::FACTORY_PANEL_BE => Some(Arc::new(
            factory_panel::FactoryPanelBlockEntity::read(nbt, position),
        )),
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
        frogport::PACKAGE_FROGPORT => {
            Some(Arc::new(frogport::FrogportBlockEntity::read(nbt, position)))
        }
        packager::PACKAGER => Some(Arc::new(packager::PackagerBlockEntity::read(
            nbt, position, false,
        ))),
        packager::REPACKAGER => Some(Arc::new(packager::PackagerBlockEntity::read(
            nbt, position, true,
        ))),
        stock_link::PACKAGER_LINK_BE => Some(Arc::new(stock_link::PackagerLinkBlockEntity::read(
            nbt, position,
        ))),
        stock_ticker::STOCK_TICKER => Some(Arc::new(stock_ticker::StockTickerBlockEntity::read(
            nbt, position,
        ))),
        _ => None,
    }
}
