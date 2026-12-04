//! Create's attached contraption actors: `HarvesterBlock` and `PloughBlock`
//! (`AttachedActorBlock`).
//!
//! These blocks act only when carried by a moving contraption (see
//! `contraption::entity`); as placed blocks they attach to a solid face and
//! copy the facing of an adjacent actor when placed against one.

use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};

use crate::block::registry::BlockActionResult;
use crate::block::{BlockBehaviour, BlockMetadata, CanPlaceAtArgs, OnPlaceArgs, UseWithItemArgs};
use crate::entity::EntityBase;
use crate::mods::create::wrench;

pub const HARVESTER: &str = "create:mechanical_harvester";
pub const PLOUGH: &str = "create:mechanical_plough";

fn is_attached_actor(block: &Block) -> bool {
    matches!(block.name, HARVESTER | PLOUGH)
}

const fn direction_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

/// Create's `AttachedActorBlock`: `create:mechanical_harvester` and
/// `create:mechanical_plough`.
pub struct AttachedActorBlock;

impl BlockMetadata for AttachedActorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[HARVESTER, PLOUGH])
    }
}

impl BlockBehaviour for AttachedActorBlock {
    /// `AttachedActorBlock.getStateForPlacement`.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        // `args.direction` is the clicked face reversed.
        let clicked_face = args.direction.opposite();
        let facing = if clicked_face.to_axis() == pumpkin_data::block_properties::Axis::Y {
            args.player
                .get_entity()
                .get_horizontal_facing()
                .opposite()
                .to_block_direction()
        } else {
            let against_pos = args.position.offset(args.direction.to_offset());
            let (against_block, against_state) = args.world.get_block_and_state(&against_pos);
            if is_attached_actor(against_block)
                && let Some(actor_facing) = super::facing_of(against_state.id)
            {
                actor_facing
            } else {
                clicked_face
            }
        };
        mods::state_with(
            args.block,
            &[
                ("facing", direction_name(facing)),
                (
                    "waterlogged",
                    if args.replacing.water_source() {
                        "true"
                    } else {
                        "false"
                    },
                ),
            ],
        )
        .unwrap_or(args.block.default_state)
        .id
    }

    /// `AttachedActorBlock.canSurvive`: needs a solid face behind it.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let Some(facing) = super::facing_of(args.state.id) else {
            return true;
        };
        let behind = args.position.offset(facing.opposite().to_offset());
        world.get_block_state(&behind).is_side_solid(facing)
    }

    /// `AttachedActorBlock.onWrenched` returns FAIL, while sneaking with a
    /// wrench takes the block off.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) && args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}
