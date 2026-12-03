//! Pumpkin's port of Create's pieces the sub-levels use. Create's other
//! content is what the profile makes of it: real to the clients, inert
//! here.

pub mod contraption;
pub mod kinetics;
pub mod super_glue;
pub mod value_settings;
pub mod wrench;

use crate::item::registry::ItemRegistry;

/// Create's `AllPackets.GLUE_IN_AREA`: where the player glued.
pub const GLUE_IN_AREA: &str = "create:glue_in_area";
/// Create's `AllPackets.GLUE_REMOVED`: the glue the player broke.
pub const GLUE_REMOVED: &str = "create:glue_removed";
/// Create's `AllPackets.VALUE_SETTINGS`: the player set a block entity's
/// value, from its value box or settings screen.
pub const VALUE_SETTINGS: &str = "create:value_settings";

/// Registers the behaviours of Create's items.
pub fn register_items(items: &mut ItemRegistry) {
    items.register(super_glue::SuperGlueItem);
    items.register(kinetics::belt::BeltConnectorItem);
    items.register(kinetics::blocks::CogwheelItem::<false>);
    items.register(kinetics::blocks::CogwheelItem::<true>);
}

/// Registers the behaviours of Create's blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(kinetics::blocks::ShaftBlock);
    blocks.register(kinetics::blocks::CogWheelBlock);
    blocks.register(kinetics::blocks::LargeCogWheelBlock);
    blocks.register(kinetics::blocks::ClutchBlock);
    blocks.register(kinetics::blocks::GearshiftBlock);
    blocks.register(kinetics::blocks::GearboxBlock);
    blocks.register(kinetics::blocks::CreativeMotorBlock);
    blocks.register(kinetics::drill::DrillBlock);
    blocks.register(kinetics::saw::SawBlock);
    blocks.register(kinetics::belt::BeltBlock);
    blocks.register(kinetics::crusher::CrushingWheelBlock);
    blocks.register(kinetics::crusher::CrushingWheelControllerBlock);
    blocks.register(contraption::bearing::MechanicalBearingBlock);
    contraption::chassis::register_blocks(blocks);
}
