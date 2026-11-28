//! Simulated's redstone magnet: a block that, powered, acts on every other
//! magnet near it, drawing or pushing each by the way they face.
//!
//! The pairs are made in [`crate::world::sublevel`] and run by the physics.
//! `S:` is `dev.simulated_team.simulated.content.blocks.redstone_magnet`.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::mods;
use pumpkin_data::{BlockDirection, BlockId, BlockStateId, FacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::{best_neighbor_signal, block_receives_redstone_power};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnPlaceArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The magnet's block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:redstone_magnet";

/// `redstoneMagnetStrength`: the moment a magnet reads at a full signal,
/// under the root.
const MAGNET_STRENGTH: f32 = 1000.0;

/// How many magnets are loaded; none means the tick has nothing to pair.
static LOADED: AtomicUsize = AtomicUsize::new(0);

/// Whether any magnet is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(Ordering::Relaxed) > 0
}

/// Simulated's `RedstoneMagnetBlock`, a `WrenchableDirectionalBlock`.
pub struct RedstoneMagnetBlock;

impl BlockMetadata for RedstoneMagnetBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[ENTITY])
    }
}

impl BlockBehaviour for RedstoneMagnetBlock {
    /// `getStateForPlacement`: the magnet faces out of the way the player
    /// looks, into it when sneaking, and starts powered as its neighbours
    /// have it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let mut nearest = entity.get_entity_facing_order()[0].to_block_direction();
        if entity.is_sneaking() {
            nearest = nearest.opposite();
        }
        let powered = block_receives_redstone_power(args.world, args.position);
        mods::state_with(
            args.block,
            &[
                ("facing", direction_name(nearest.opposite())),
                ("powered", bool_name(powered)),
            ],
        )
        .map_or(args.block.default_state.id, |state| state.id)
    }

    /// `neighborChanged`: the block entity hears of the signal, and
    /// `POWERED` follows the neighbours.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(magnet) = RedstoneMagnetBlockEntity::of(&entity)
        {
            magnet.update_signal(args.world);
        }
        let state = args.world.get_block_state_id(args.position);
        let powered = block_receives_redstone_power(args.world, args.position);
        if mods::state_prop(state, "powered") == Some(bool_name(powered)) {
            return;
        }
        if let Some(next) = with(args.block, state, "powered", bool_name(powered)) {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        }
    }

    /// The wrench turns it: `WrenchableDirectionalBlock` turns the facing a
    /// quarter about the face, and leaves one that lies along the face.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            wrench::use_on(&args)
        } else {
            BlockActionResult::PassToDefaultBlockAction
        }
    }
}

/// How a state's `powered` property says `powered`.
const fn bool_name(powered: bool) -> &'static str {
    if powered { "true" } else { "false" }
}

/// What the magnet remembers: `IsPowered` and `SignalStrength`.
#[derive(Default)]
struct MagnetData {
    powered: bool,
    signal_strength: u8,
}

/// Simulated's `RedstoneMagnetBlockEntity`.
pub struct RedstoneMagnetBlockEntity {
    position: BlockPos,
    data: Mutex<MagnetData>,
}

impl RedstoneMagnetBlockEntity {
    /// A fresh magnet at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        Self {
            position,
            data: Mutex::new(MagnetData::default()),
        }
    }

    /// The magnet behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> MutexGuard<'_, MagnetData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `updateSignal`: the best signal its neighbours give, and whether
    /// any does; the clients hear of a change.
    fn update_signal(&self, world: &Arc<World>) {
        let signal = best_neighbor_signal(world, &self.position);
        let changed = {
            let mut data = self.lock();
            let changed = data.signal_strength != signal;
            if changed {
                data.signal_strength = signal;
                data.powered = signal > 0;
            }
            changed
        };
        if changed && let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `magnetActive`: a magnet with a signal works on others.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.lock().signal_strength > 0
    }

    /// `setMagneticMoment`: the way the magnet in `state` faces, as long as
    /// its signal over fifteen is of the strength under the root, in the
    /// block's own coordinates.
    #[must_use]
    pub fn moment(&self, state: BlockStateId) -> [f32; 3] {
        let offset = facing(state).unwrap_or(BlockDirection::North).to_offset();
        let scale = f32::from(self.lock().signal_strength) / 15.0 * MAGNET_STRENGTH.sqrt();
        [
            offset.x as f32 * scale,
            offset.y as f32 * scale,
            offset.z as f32 * scale,
        ]
    }
}

impl Drop for RedstoneMagnetBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl BlockEntity for RedstoneMagnetBlockEntity {
    /// `write`: what the client draws its field by, and all the server keeps.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_bool("IsPowered", data.powered);
        nbt.put_int("SignalStrength", i32::from(data.signal_strength));
    }

    /// `read`.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let magnet = Self::new(position);
        let mut data = magnet.lock();
        data.powered = nbt.get_bool("IsPowered").unwrap_or(false);
        data.signal_strength = nbt.get_int("SignalStrength").unwrap_or(0).clamp(0, 15) as u8;
        drop(data);
        magnet
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::Block;

    use super::*;

    #[test]
    fn a_magnet_keeps_its_signal_in_nbt_and_reads_a_moment_by_it() {
        crate::mods::profile::tests::install_test_profile();
        let position = BlockPos::new(10, 64, -7);
        let magnet = RedstoneMagnetBlockEntity::new(position);
        assert!(!magnet.is_active());
        assert_eq!(magnet.moment(Block::AIR.default_state.id), [0.0; 3]);

        let mut nbt = NbtCompound::new();
        nbt.put_bool("IsPowered", true);
        nbt.put_int("SignalStrength", 15);
        let read = RedstoneMagnetBlockEntity::from_nbt(&nbt, position);
        assert!(read.is_active());
        let east = mods::state_with(
            Block::from_registry_key("simulated:redstone_magnet").expect("magnet"),
            &[("facing", "east"), ("powered", "true")],
        )
        .expect("state")
        .id;
        assert_eq!(read.moment(east), [MAGNET_STRENGTH.sqrt(), 0.0, 0.0]);
    }
}
