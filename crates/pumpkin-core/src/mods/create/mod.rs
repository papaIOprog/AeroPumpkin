//! Pumpkin's port of Create's pieces the sub-levels use. Create's other
//! content is what the profile makes of it: real to the clients, inert
//! here.

pub mod contraption;
pub mod decoration;
pub mod displays;
pub mod equipment;
pub mod fluids;
pub mod kinetics;
pub mod logistics;
pub mod observers;
pub mod palette;
pub mod potato_cannon;
pub mod rails_bells;
pub mod redstone;
pub mod redstone_link;
pub mod schematics;
pub mod super_glue;
pub mod trains;
pub mod value_settings;
pub mod wrench;

use std::sync::atomic::{AtomicU32, Ordering};

use pumpkin_data::registry::RegistryEntryData;
use pumpkin_protocol::java::client::play::CCustomPayload;

use crate::data::datapack::damage_type_loader::{
    DamageEffectsWrapper, DamageScalingWrapper, DamageTypeDefinition, to_registry_entry,
};
use crate::item::registry::ItemRegistry;
use crate::net::ClientPlatform;

/// Create's `AllPackets.GLUE_IN_AREA`: where the player glued.
pub const GLUE_IN_AREA: &str = "create:glue_in_area";
/// Create's `AllPackets.GLUE_REMOVED`: the glue the player broke.
pub const GLUE_REMOVED: &str = "create:glue_removed";
/// Create's `AllPackets.VALUE_SETTINGS`: the player set a block entity's
/// value, from its value box or settings screen.
pub const VALUE_SETTINGS: &str = "create:value_settings";
/// Create's `AllPackets.CONTRAPTION_INTERACT`: the player interacted with a
/// block on a moving contraption (e.g. opened a mounted chest).
pub const CONTRAPTION_INTERACT: &str = "create:contraption_interact";
/// Create's `AllPackets.SERVER_SPEED`: periodic tickrate pulse read by
/// `ServerSpeedProvider` on the client.
pub const SERVER_SPEED: &str = "create:server_speed";
/// `CServer.tickrateSyncTimer` default (20 ticks -> pulse every 21 ticks).
const SERVER_SPEED_INTERVAL: u32 = 20;
static SERVER_SPEED_TIMER: AtomicU32 = AtomicU32::new(0);

/// `ServerSpeedProvider.serverTick`: pulses `create:server_speed` every
/// `tickrateSyncTimer` ticks so client-side bearing and contraption
/// interpolation runs at 1.0 instead of staying at 0.0.
pub fn tick_server_speed(server: &crate::server::Server) {
    if !super::present("create") {
        return;
    }
    for world in server.worlds.load().iter() {
        redstone_link::tick_world(world);
        for player in world.players.load().iter() {
            rails_bells::tick_haunted_bell_pulser(player);
            equipment::tick_backtank_breathing(player);
        }
    }
    trains::tick_server(server);
    if SERVER_SPEED_TIMER.fetch_add(1, Ordering::Relaxed) < SERVER_SPEED_INTERVAL {
        return;
    }
    SERVER_SPEED_TIMER.store(0, Ordering::Relaxed);
    let packet = CCustomPayload::new(SERVER_SPEED, &[]);
    for world in server.worlds.load().iter() {
        for player in world.players.load().iter() {
            if let ClientPlatform::Java(client) = &*player.client
                && client.has_mod_channel(SERVER_SPEED)
                && let Ok(bytes) = client.serialize_packet(&packet)
            {
                client.try_enqueue_packet(bytes);
            }
        }
    }
}

/// Registers the behaviours of Create's items, and how the data components
/// its items carry travel.
pub fn register_items(items: &mut ItemRegistry) {
    pumpkin_protocol::codec::modded_component::register_modded_component(
        kinetics::belt::BELT_FIRST_SHAFT,
        pumpkin_protocol::codec::modded_component::ModdedComponentCodec::BlockPos,
    );
    trains::register_items(items);
    logistics::filter::register_components();
    logistics::package::register_components();
    redstone_link::register_components();
    displays::register_components();
    equipment::register_components();
    schematics::register_components();
    trains::register_components();
    items.register(super_glue::SuperGlueItem);
    items.register(wrench::WrenchItem);
    items.register(kinetics::belt::BeltConnectorItem);
    items.register(kinetics::blocks::CogwheelItem::<false>);
    items.register(kinetics::blocks::CogwheelItem::<true>);
    items.register(kinetics::blocks::ShaftItem);
    items.register(logistics::chute::ChuteItem);
    items.register(logistics::vault::ItemVaultItem);
    items.register(logistics::package::PackageItem);
    items.register(logistics::frogport::FrogportItem);
    items.register(logistics::postbox::PostboxItem);
    items.register(logistics::ejector::WeightedEjectorItem);
    items.register(logistics::stock_link::LogisticallyLinkedItem);
    items.register(redstone_link::LinkedControllerItem);
    items.register(displays::DisplayLinkItem);
    items.register(kinetics::arm::ArmItem);
    items.register(kinetics::machines::burner::EmptyBlazeBurnerItem);
    items.register(contraption::cart::CartAssemblerBlockItem);
    items.register(potato_cannon::PotatoCannonItem);
    decoration::register_items(items);
    fluids::register_items(items);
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
    blocks.register(kinetics::relays::EncasedCogwheelBlock::<false>);
    blocks.register(kinetics::relays::EncasedCogwheelBlock::<true>);
    blocks.register(kinetics::relays::ChainDriveBlock::<false>);
    blocks.register(kinetics::relays::ChainDriveBlock::<true>);
    blocks.register(kinetics::relays::SpeedControllerBlock);
    blocks.register(kinetics::relays::GaugeBlock::<false>);
    blocks.register(kinetics::relays::GaugeBlock::<true>);
    blocks.register(kinetics::relays::SequencedGearshiftBlock);
    blocks.register(kinetics::generators::CrankBlock::<false>);
    blocks.register(kinetics::generators::CrankBlock::<true>);
    blocks.register(kinetics::generators::WaterWheelBlock);
    blocks.register(kinetics::generators::LargeWaterWheelBlock);
    blocks.register(kinetics::generators::WaterWheelStructuralBlock);
    blocks.register(kinetics::drill::DrillBlock);
    blocks.register(kinetics::saw::SawBlock);
    blocks.register(kinetics::turntable::TurntableBlock);
    blocks.register(kinetics::belt::BeltBlock);
    blocks.register(kinetics::crusher::CrushingWheelBlock);
    blocks.register(kinetics::crusher::CrushingWheelControllerBlock);
    blocks.register(kinetics::arm::ArmBlock);
    blocks.register(kinetics::machines::millstone::MillstoneBlock);
    blocks.register(kinetics::machines::basin::BasinBlock);
    blocks.register(kinetics::machines::burner::BlazeBurnerBlock);
    blocks.register(kinetics::machines::burner::LitBlazeBurnerBlock);
    blocks.register(kinetics::machines::press::PressBlock);
    blocks.register(kinetics::machines::mixer::MixerBlock);
    blocks.register(kinetics::machines::fan::EncasedFanBlock);
    blocks.register(kinetics::machines::fan::NozzleBlock);
    blocks.register(kinetics::machines::deployer::DeployerBlock);
    blocks.register(kinetics::machines::crafter::MechanicalCrafterBlock);
    blocks.register(kinetics::machines::cuckoo::CuckooClockBlock);
    blocks.register(kinetics::chain_conveyor::ChainConveyorBlock);
    blocks.register(contraption::bearing::MechanicalBearingBlock);
    blocks.register(contraption::bearing::WindmillBearingBlock);
    blocks.register(contraption::clockwork::ClockworkBearingBlock);
    blocks.register(contraption::propeller::PropellerBlock::<false>);
    blocks.register(contraption::propeller::PropellerBlock::<true>);
    blocks.register(contraption::propeller::PropellerBearingBlock::<false>);
    blocks.register(contraption::propeller::PropellerBearingBlock::<true>);
    blocks.register(contraption::elevator::ElevatorPulleyBlock);
    blocks.register(contraption::elevator::ElevatorContactBlock);
    blocks.register(contraption::elevator::RedstoneContactBlock);
    blocks.register(contraption::sticker::StickerBlock);
    blocks.register(contraption::piston::MechanicalPistonBlock);
    blocks.register(contraption::piston::PistonExtensionPoleBlock);
    blocks.register(contraption::piston::MechanicalPistonHeadBlock);
    blocks.register(contraption::pulley::RopePulleyBlock);
    blocks.register(contraption::pulley::RopeSegmentBlock);
    blocks.register(contraption::gantry::GantryShaftBlock);
    blocks.register(contraption::gantry::GantryCarriageBlock);
    blocks.register(contraption::controls::ContraptionControlsBlock);
    blocks.register(contraption::psi::PortableStorageInterfaceBlock);
    blocks.register(contraption::psi::PortableFluidInterfaceBlock);
    blocks.register(contraption::roller::RollerBlock);
    blocks.register(contraption::cart::CartAssemblerBlock);
    blocks.register(contraption::cart::MinecartAnchorBlock);
    blocks.register(contraption::actors::AttachedActorBlock);
    blocks.register(contraption::seat::SeatBlock);
    blocks.register(logistics::depot::DepotBlock);
    blocks.register(logistics::ejector::WeightedEjectorBlock);
    blocks.register(logistics::tunnel::TunnelBlock::<false>);
    blocks.register(logistics::tunnel::TunnelBlock::<true>);
    blocks.register(logistics::table_cloth::TableClothBlock);
    blocks.register(logistics::postbox::PostboxBlock);
    blocks.register(logistics::redstone_requester::RedstoneRequesterBlock);
    blocks.register(logistics::factory_panel::FactoryPanelBlock);
    blocks.register(logistics::chute::ChuteBlock);
    blocks.register(logistics::chute::SmartChuteBlock);
    blocks.register(logistics::funnel::FunnelBlock);
    blocks.register(logistics::funnel::BeltFunnelBlock);
    blocks.register(logistics::vault::ItemVaultBlock);
    blocks.register(logistics::storage::CreativeCrateBlock);
    blocks.register(logistics::storage::ItemHatchBlock);
    blocks.register(logistics::frogport::FrogportBlock);
    blocks.register(logistics::packager::PackagerBlock);
    blocks.register(logistics::stock_link::PackagerLinkBlock);
    blocks.register(logistics::stock_ticker::StockTickerBlock);
    contraption::chassis::register_blocks(blocks);
    decoration::register_blocks(blocks);
    palette::register_blocks(blocks);
    redstone::register_blocks(blocks);
    fluids::register_blocks(blocks);
    redstone_link::register_blocks(blocks);
    observers::register_blocks(blocks);
    displays::register_blocks(blocks);
    rails_bells::register_blocks(blocks);
    equipment::register_blocks(blocks);
    trains::register_blocks(blocks);
}

/// Create's `AllDamageTypes`.
///
/// Synced in `minecraft:damage_type` during configuration so client-side
/// actors (`SawMovementBehaviour`, `DrillMovementBehaviour`, crushing wheels,
/// etc.) resolve their damage sources without crashing.
#[must_use]
pub fn damage_type_entries() -> Vec<RegistryEntryData> {
    let entries: &[(
        &str,
        &str,
        DamageScalingWrapper,
        f32,
        Option<DamageEffectsWrapper>,
    )] = &[
        (
            "create:crush",
            "create.crush",
            DamageScalingWrapper::Always,
            0.0,
            None,
        ),
        (
            "create:cuckoo_surprise",
            "create.cuckoo_surprise",
            DamageScalingWrapper::Always,
            0.1,
            None,
        ),
        (
            "create:fan_fire",
            "create.fan_fire",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            Some(DamageEffectsWrapper::Burning),
        ),
        (
            "create:fan_lava",
            "create.fan_lava",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            Some(DamageEffectsWrapper::Burning),
        ),
        (
            "create:mechanical_drill",
            "create.mechanical_drill",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            None,
        ),
        (
            "create:mechanical_roller",
            "create.mechanical_roller",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            None,
        ),
        (
            "create:mechanical_saw",
            "create.mechanical_saw",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            None,
        ),
        (
            "create:potato_cannon",
            "create.potato_cannon",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            None,
        ),
        (
            "create:run_over",
            "create.run_over",
            DamageScalingWrapper::WhenCausedByLivingNonPlayer,
            0.0,
            None,
        ),
    ];
    entries
        .iter()
        .map(|&(id, message_id, scaling, exhaustion, effects)| {
            to_registry_entry(
                id.to_owned(),
                &DamageTypeDefinition {
                    message_id: message_id.to_owned(),
                    scaling,
                    exhaustion,
                    effects,
                    death_message_type: None,
                },
            )
        })
        .collect()
}
