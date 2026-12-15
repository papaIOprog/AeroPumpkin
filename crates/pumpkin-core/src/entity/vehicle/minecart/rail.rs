//! `BaseRailBlock.isRail` and `getRailDirection`, for vanilla's rails and for
//! Create's, which are `BaseRailBlock`s of their own.

use pumpkin_data::Block;
use pumpkin_data::BlockStateId;
use pumpkin_data::block_properties::{
    BlockProperties, PoweredRailLikeProperties, RailLikeProperties, RailShape,
};
use pumpkin_data::tag::{self, Taggable};

use crate::block::blocks::redstone::rails::StraightRailShapeExt;
use crate::mods::create::contraption::cart::{self, CART_ASSEMBLER};
use crate::mods::create::rails_bells::{self, CONTROLLER_RAIL};

/// `BaseRailBlock.isRail`: a `#minecraft:rails` block, or a rail Create adds.
#[must_use]
pub fn is_rail(block: &Block) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_RAILS) || is_create_rail(block)
}

/// Whether `entity` is one of the `AbstractMinecart` types.
#[must_use]
pub const fn is_minecart(entity: &crate::entity::Entity) -> bool {
    use pumpkin_data::entity::EntityType;
    matches!(
        entity.entity_type.id,
        id if id == EntityType::MINECART.id
            || id == EntityType::CHEST_MINECART.id
            || id == EntityType::FURNACE_MINECART.id
            || id == EntityType::HOPPER_MINECART.id
            || id == EntityType::TNT_MINECART.id
            || id == EntityType::COMMAND_BLOCK_MINECART.id
    )
}

/// `BaseRailBlock.getRailDirection`.
#[must_use]
pub fn shape(block: &Block, state: BlockStateId) -> Option<RailShape> {
    if RailLikeProperties::handles_block_id(block.id) {
        return Some(RailLikeProperties::from_state_id(state).shape);
    }
    if PoweredRailLikeProperties::handles_block_id(block.id) {
        return Some(
            PoweredRailLikeProperties::from_state_id(state)
                .shape
                .as_shape(),
        );
    }
    rails_bells::controller_rail_shape(block, state)
        .or_else(|| cart::rail_shape_for_cart(block, state))
}

fn is_create_rail(block: &Block) -> bool {
    block.name == CONTROLLER_RAIL || block.name == CART_ASSEMBLER
}
