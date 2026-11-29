//! Create's drill: while it turns, it breaks the block in front of it and
//! hurts what stands in it. `C:` is `com.simibubi.create.content.kinetics.drill`.

use pumpkin_data::fluid::Fluid;
use pumpkin_data::{BlockId, BlockState, BlockStateId, FacingExt};

use super::blocks::preferred_facing;
use super::breaking::{BreakingBlockEntity, entity_inside};
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnEntityCollisionArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    PathComputationType, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, with};

/// Create's `DrillBlock`.
pub struct DrillBlock;

impl BlockMetadata for DrillBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &["create:mechanical_drill"])
    }
}

impl BlockBehaviour for DrillBlock {
    /// `DirectionalKineticBlock.getStateForPlacement`: away from the shaft
    /// beside it, or the other way from the way the player looks; in water,
    /// waterlogged.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let sneaking = entity.is_sneaking();
        let facing = match preferred_facing(args.world, args.position) {
            Some(side) if !sneaking => side.opposite(),
            _ => {
                let nearest = entity.get_entity_facing_order()[0].to_block_direction();
                if sneaking {
                    nearest
                } else {
                    nearest.opposite()
                }
            }
        };
        let fluid = args.world.get_fluid(args.position);
        let water = fluid.id == Fluid::WATER.id || fluid.id == Fluid::FLOWING_WATER.id;
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing),
        )
        .and_then(|state| {
            with(
                args.block,
                state,
                "waterlogged",
                if water { "true" } else { "false" },
            )
        })
        .unwrap_or(args.block.default_state.id)
    }

    /// `neighborChanged`: the block in front is looked at on the next tick.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if let Some(entity) = args.world.get_block_entity(args.position)
            && let Some(drill) = entity.as_any().downcast_ref::<BreakingBlockEntity>()
        {
            drill.destroy_next_tick();
        }
    }

    /// `entityInside`: what stands in a turning drill is hurt.
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        entity_inside(&args);
    }

    /// The wrench turns it the way a `WrenchableDirectionalBlock`'s
    /// `getRotatedBlockState` goes.
    fn placed(&self, args: PlacedArgs<'_>) {
        super::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            wrench::use_on(&args)
        } else {
            BlockActionResult::PassToDefaultBlockAction
        }
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}
