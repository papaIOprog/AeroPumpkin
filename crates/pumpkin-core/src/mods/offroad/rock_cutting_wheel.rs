//! Offroad's rock cutting wheel: the actor a borehead bearing mines with.
//!
//! On its own it does nothing; on a borehead's contraption it tells the
//! bearing, each tick, where it rolls (`borehead::wheel_tick`), and the
//! bearing breaks what lies under that. The client spins it by the
//! bearing's speed. `O:` is `dev.ryanhcode.offroad.content.blocks.rock_cutting_wheel`.

use std::any::Any;

use pumpkin_data::{BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::block::{BlockBehaviour, BlockMetadata, OnPlaceArgs};
use crate::entity::EntityBase;
use crate::mods::simulated::directional_axis::placed;

/// `OffroadBlockEntityTypes.ROCKCUTTING_WHEEL_BLOCK_ENTITY`.
pub const ENTITY: &str = "offroad:rockcutting_wheel";

/// `RockCuttingWheelBlock`, an `AbstractDirectionalAxisBlock` whose
/// `BlockMovementChecks` fasten it to all it touches but what it faces,
/// which it does not hold up either (`attachment.rs`).
pub struct RockCuttingWheelBlock;

impl BlockMetadata for RockCuttingWheelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("offroad", &[super::ROCK_CUTTING_WHEEL])
    }
}

impl BlockBehaviour for RockCuttingWheelBlock {
    /// `AbstractDirectionalAxisBlock.getStateForPlacement`: facing the face
    /// clicked; `direction` is the way to the block behind it.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        placed(
            args.block,
            args.direction.opposite(),
            entity.get_horizontal_facing(),
            entity.is_sneaking(),
        )
        .map_or(args.block.default_state.id, |state| state.id)
    }
}

/// `RockCuttingWheelBlockEntity`: keeps nothing the server works with; its
/// ticking is the client's wheel animation.
pub struct RockCuttingWheelBlockEntity {
    position: BlockPos,
}

impl RockCuttingWheelBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self { position }
    }
}

impl BlockEntity for RockCuttingWheelBlockEntity {
    fn write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn from_nbt(_nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::new(position)
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
