//! Create's sticker: a redstone-toggled slime face that sticks to the block
//! in front of it while extended and lets go when retracted.
//!
//! Ported from `com.simibubi.create.content.contraptions.chassis.StickerBlock`
//! and `StickerBlockEntity` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::Arc;

use pumpkin_data::{BlockDirection, BlockId, BlockStateId, FacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnPlaceArgs, PlacedArgs,
    UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs, stop_vertical_movement_after_fall,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, flag, set_props};
use crate::mods::create::wrench;
use crate::world::World;

/// `AllBlocks.STICKER` / `AllBlockEntityTypes.STICKER`.
pub const STICKER: &str = "create:sticker";

/// Create's `StickerBlockEntity`: holds no extra NBT; client sync triggers
/// its piston extension animation toward `extended`.
pub struct StickerBlockEntity {
    position: BlockPos,
}

impl StickerBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self { position }
    }
}

impl BlockEntity for StickerBlockEntity {
    fn resource_location(&self) -> &'static str {
        STICKER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn from_nbt(_nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::new(position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        Some(NbtCompound::new())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `StickerBlock` (`create:sticker`).
pub struct StickerBlock;

impl BlockMetadata for StickerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[STICKER])
    }
}

impl BlockBehaviour for StickerBlock {
    /// `StickerBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let looking = args.player.get_entity().get_facing().to_block_direction();
        let facing = if args.player.get_entity().is_sneaking() {
            looking
        } else {
            looking.opposite()
        };
        let powered = block_receives_redstone_power(args.world, args.position);
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("powered", bool_str(powered)),
                ("extended", "false"),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(StickerBlockEntity::new(*args.position)));
        }
    }

    /// `StickerBlock.neighborChanged`: toggles `EXTENDED` on a rising redstone
    /// edge and syncs the block entity for the animation.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let previously_powered = flag(state, "powered");
        let powered = block_receives_redstone_power(args.world, args.position);
        if previously_powered == powered {
            return;
        }
        let extended = if powered {
            !flag(state, "extended")
        } else {
            flag(state, "extended")
        };
        let next = set_props(
            args.block,
            state,
            &[
                ("powered", bool_str(powered)),
                ("extended", bool_str(extended)),
            ],
        );
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        if let Some(entity) = args.world.get_block_entity(args.position) {
            args.world.update_block_entity(&entity);
        }
    }

    /// `WrenchableDirectionalBlock.onWrenched`.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `StickerBlock.updateEntityAfterFallOn`: slime bounce when facing up.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        let entity = args.entity;
        let base = entity.get_entity();
        let pos = base.block_pos.load();
        let world = base.world.load();
        let state = world.get_block_state_id(&pos);
        if super::facing_of(state) != Some(BlockDirection::Up) || base.is_sneaking() {
            stop_vertical_movement_after_fall(entity);
            return;
        }
        let velocity = base.velocity.load();
        if velocity.y < 0.0 {
            let factor = if entity.get_living_entity().is_some() {
                1.0
            } else {
                0.8
            };
            base.velocity
                .store(Vector3::new(velocity.x, -velocity.y * factor, velocity.z));
        }
    }
}

/// Whether `block` at `pos` is an extended sticker pointing `towards`, and the
/// neighbour at `pos + towards` is supportive on `towards.opposite()`.
pub(super) fn attached_towards(
    world: &Arc<World>,
    block: &pumpkin_data::Block,
    state: BlockStateId,
    pos: &BlockPos,
    towards: BlockDirection,
) -> bool {
    if block.name != STICKER || !flag(state, "extended") || super::facing_of(state) != Some(towards)
    {
        return false;
    }
    let neighbor_pos = pos.offset(towards.to_offset());
    let (neighbor_block, neighbor_state) = world.get_block_and_state(&neighbor_pos);
    !crate::world::sublevel::attachment::not_supportive(
        neighbor_block,
        neighbor_state,
        towards.opposite(),
    )
}
