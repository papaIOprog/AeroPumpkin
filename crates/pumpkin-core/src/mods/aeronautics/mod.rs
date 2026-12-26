//! Pumpkin's port of Create: Aeronautics: the skin of its balloons and
//! what heats them, the levitite its blend grows into, and the gust a leak
//! lets out.
//!
//! The lift itself is in `pumpkin-sublevel`; `A:` is
//! `dev.eriksonn.aeronautics`.

pub mod balloon;
pub mod envelope;
pub mod gust;
pub mod heater;
pub mod levitite;
pub mod mounted_potato_cannon;

use crate::block::registry::BlockRegistry;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::block::entities::BlockEntity;

/// Registers the behaviours of Aeronautics' blocks.
pub fn register_blocks(blocks: &mut BlockRegistry) {
    blocks.register(envelope::EnvelopeBlock);
    blocks.register(envelope::EnvelopeEncasedShaftBlock);
    blocks.register(heater::AdjustableBurnerBlock);
    blocks.register(heater::SteamVentBlock);
    blocks.register(mounted_potato_cannon::MountedPotatoCannonBlock);
}

/// The block entity of the mod's type `kind` (`namespace:path`) whose logic
/// Pumpkin runs, as a new one at `position`; `None` for any other.
pub(crate) fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        heater::BURNER => Some(Arc::new(heater::AdjustableBurnerBlockEntity::new(position))),
        heater::VENT => Some(Arc::new(heater::SteamVentBlockEntity::new(position))),
        mounted_potato_cannon::MOUNTED_POTATO_CANNON => Some(Arc::new(
            mounted_potato_cannon::MountedPotatoCannonBlockEntity::new(position),
        )),
        _ => None,
    }
}

/// The same from the NBT a chunk or a move kept of it.
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &pumpkin_nbt::compound::NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        heater::BURNER => Some(Arc::new(
            <heater::AdjustableBurnerBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        heater::VENT => Some(Arc::new(
            <heater::SteamVentBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        mounted_potato_cannon::MOUNTED_POTATO_CANNON => Some(Arc::new(
            <mounted_potato_cannon::MountedPotatoCannonBlockEntity as BlockEntity>::from_nbt(
                nbt, position,
            ),
        )),
        _ => None,
    }
}

/// How `state`'s property `name` reads `true`.
fn flag(state: pumpkin_data::BlockStateId, name: &str) -> bool {
    pumpkin_data::mods::state_prop(state, name) == Some("true")
}

/// `state` with its properties set as `updates` says, when the block has
/// such a state; `state` itself otherwise.
fn with_props(
    block: &pumpkin_data::Block,
    state: pumpkin_data::BlockStateId,
    updates: &[(&str, &str)],
) -> pumpkin_data::BlockStateId {
    let props: Vec<(&str, &str)> = pumpkin_data::mods::state_props(state)
        .iter()
        .map(|(key, value)| {
            (
                *key,
                updates
                    .iter()
                    .find(|(name, _)| *name == *key)
                    .map_or(*value, |(_, way)| *way),
            )
        })
        .collect();
    pumpkin_data::mods::state_with(block, &props).map_or(state, |next| next.id)
}
