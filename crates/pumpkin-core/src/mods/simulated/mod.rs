//! Pumpkin's port of Simulated, the physics half of Create: Aeronautics.
//!
//! Its physics assembler, its two ways of holding blocks together, its
//! handles, its springs, its sensors, its redstone magnets and its creative
//! physics staff.
//! Simulated's other content is what the profile makes of it: real to the
//! clients, inert here.

pub mod analog_transmission;
pub mod auger;
pub mod directional_axis;
pub mod directional_gearshift;
pub mod docking_connector;
pub mod handle;
pub mod honey_glue;
pub mod laser;
pub mod linked_receiver;
pub mod magnet;
pub mod merging_glue;
pub mod nameplate;
pub mod nav_table;
pub mod physics_assembler;
pub mod physics_staff;
pub mod portable_engine;
pub mod redstone;
pub mod rope;
pub mod sensor;
pub mod spring;
pub mod steering_wheel;
pub mod swivel_bearing;
pub mod throttle_lever;
pub mod torsion_spring;
pub mod typewriter;

use std::sync::Arc;

use crate::block::entities::BlockEntity;
use crate::item::registry::ItemRegistry;

/// The channel ids of Simulated's packets, `VeilPacketManager.create("simulated", "0.1")`.
/// `S:AssemblePacket`: the player pulled the assembler at a block all the way.
pub const ASSEMBLE: &str = "simulated:assemble";
/// `S:PhysicsAssemblerFlickAndHoldLeverPacket`: how the assembler's lever stands now.
pub const FLICK_ASSEMBLER_LEVER: &str = "simulated:flick_assembler_lever";
/// `S:PhysicsAssemblerFailedPacket`: the assembler could not do what was asked.
pub const ASSEMBLER_FAILED: &str = "simulated:assembler_failed";
/// `S:PhysicsStaffActionPacket`: a lock or the end of a drag.
pub const PHYSICS_STAFF_ACTION: &str = "simulated:physics_staff_action";
/// `S:PhysicsStaffDragPacket`: where the player drags a sub-level.
pub const PHYSICS_STAFF_DRAG: &str = "simulated:physics_staff_drag";
/// `S:PhysicsStaffBeamPacket`: the flash of a lock, for the others watching.
pub const PHYSICS_STAFF_BEAM: &str = "simulated:physics_staff_beam";
/// `S:PhysicsStaffLocksPacket`: the locked sub-levels of a dimension.
pub const PHYSICS_STAFF_LOCKS: &str = "simulated:physics_staff_locks";
/// `S:PhysicsStaffDragSessionsPacket`: who drags which sub-level, and where.
pub const PHYSICS_STAFF_DRAG_SESSIONS: &str = "simulated:physics_staff_drag_sessions";
/// `S:HoneyGlueSpawnPacket`: the player glued from one block to another.
pub const HONEY_GLUE_SPAWN: &str = "simulated:honey_glue_spawn";
/// `S:HoneyGlueChangeBoundsPacket`: a honey glue's box changed.
pub const HONEY_GLUE_CHANGE_BOUNDS: &str = "simulated:honey_glue_change_bounds";
/// `S:HoneyGlueSyncBoundsPacket`: where a honey glue is now.
pub const HONEY_GLUE_SYNC: &str = "simulated:honey_glue_sync";
/// `S:UpdatePlayerUsingHandlePacket`: a player holds a handle, or lets it go.
pub const UPDATE_PLAYER_HANDLE: &str = "simulated:update_player_handle";
/// `S:ClientboundPlayersHoldingHandlePacket`: who holds a handle.
pub const PLAYERS_HOLDING_HANDLES: &str = "simulated:players_holding_handles";
/// `S:PlaceSpringPacket`: the player linked two blocks with a spring.
pub const PLACE_SPRING: &str = "simulated:place_spring";
/// `S:PlaceMergingGluePacket`: the player linked two sub-levels with
/// merging glue.
pub const PLACE_MERGING_GLUE: &str = "simulated:place_merging_glue";
/// `S:ConfigureAltitudeSensorPacket`: the sensor's range, from its screen.
pub const CONFIGURE_ALTITUDE_SENSOR: &str = "simulated:configure_altitude_sensor";

/// Registers the behaviours of Simulated's blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(physics_assembler::PhysicsAssemblerBlock);
    blocks.register(handle::HandleBlock);
    blocks.register(directional_gearshift::DirectionalGearshiftBlock);
    blocks.register(portable_engine::PortableEngineBlock);
    blocks.register(throttle_lever::ThrottleLeverBlock);
    blocks.register(auger::AugerShaftBlock);
    blocks.register(steering_wheel::SteeringWheelBlock);
    blocks.register(redstone::RedstoneInductorBlock);
    blocks.register(redstone::RedstoneAccumulatorBlock);
    blocks.register(linked_receiver::DirectionalLinkedReceiverBlock);
    blocks.register(linked_receiver::ModulatingLinkedReceiverBlock);
    blocks.register(nameplate::NameplateBlock);
    blocks.register(laser::LaserPointerBlock);
    blocks.register(laser::LaserSensorBlock);
    blocks.register(laser::OpticalSensorBlock);
    blocks.register(nav_table::NavTableBlock);
    blocks.register(typewriter::LinkedTypewriterBlock);
    blocks.register(torsion_spring::TorsionSpringBlock);
    blocks.register(analog_transmission::AnalogTransmissionBlock);
    blocks.register(merging_glue::MergingGlueBlock);
    blocks.register(swivel_bearing::SwivelBearingBlock);
    blocks.register(swivel_bearing::SwivelPlateBlock);
    blocks.register(docking_connector::DockingConnectorBlock);
    blocks.register(docking_connector::PairedDockingConnectorBlock);
    blocks.register(magnet::RedstoneMagnetBlock);
    blocks.register(sensor::AltitudeSensorBlock);
    blocks.register(sensor::GimbalSensorBlock);
    blocks.register(sensor::VelocitySensorBlock);
    blocks.register(spring::SpringBlock);
    blocks.register(rope::RopeConnectorBlock);
    blocks.register(rope::RopeWinchBlock);
}

/// Registers the behaviours of Simulated's items, and how the data
/// components its items carry travel.
pub fn register_items(items: &mut ItemRegistry) {
    items.register(auger::AugerItem);
    items.register(honey_glue::HoneyGlueItem);
    items.register(physics_staff::PhysicsStaffItem);
    items.register(spring::SpringItem);
    items.register(rope::RopeCouplingItem);
    nav_table::register_components();
    rope::register_components();
}

/// The block entity of the mod's type `kind` (`namespace:path`) whose
/// logic Pumpkin runs, as a new one at `position`; `None` for any other.
pub(crate) fn create_block_entity(
    kind: &str,
    position: pumpkin_util::math::position::BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        spring::ENTITY => Some(Arc::new(spring::SpringBlockEntity::new(position))),
        magnet::ENTITY => Some(Arc::new(magnet::RedstoneMagnetBlockEntity::new(position))),
        portable_engine::ENTITY => Some(Arc::new(portable_engine::PortableEngineBlockEntity::new(
            position,
        ))),
        throttle_lever::ENTITY => Some(Arc::new(throttle_lever::ThrottleLeverBlockEntity::new(
            position,
        ))),
        auger::ENTITY => Some(Arc::new(auger::AugerShaftBlockEntity::new(position))),
        nameplate::ENTITY => Some(Arc::new(nameplate::NameplateBlockEntity::new(position))),
        laser::POINTER => Some(Arc::new(laser::LaserBlockEntity::new(
            laser::POINTER,
            position,
        ))),
        laser::SENSOR_ENTITY => Some(Arc::new(laser::LaserBlockEntity::new(
            laser::SENSOR_ENTITY,
            position,
        ))),
        laser::OPTICAL => Some(Arc::new(laser::LaserBlockEntity::new(
            laser::OPTICAL,
            position,
        ))),
        nav_table::ENTITY => Some(Arc::new(nav_table::NavTableBlockEntity::new(position))),
        typewriter::ENTITY => Some(Arc::new(typewriter::LinkedTypewriterBlockEntity::new(
            position,
        ))),
        torsion_spring::ENTITY => Some(Arc::new(torsion_spring::TorsionSpringBlockEntity::new(
            position,
        ))),
        analog_transmission::ENTITY => Some(Arc::new(
            analog_transmission::AnalogTransmissionBlockEntity::new(position),
        )),
        merging_glue::ENTITY => Some(Arc::new(merging_glue::MergingGlueBlockEntity::new(
            position,
        ))),
        swivel_bearing::ENTITY => Some(Arc::new(swivel_bearing::SwivelBearingBlockEntity::new(
            position,
        ))),
        swivel_bearing::PLATE_ENTITY => Some(Arc::new(
            swivel_bearing::SwivelPlateBlockEntity::new(position),
        )),
        docking_connector::ENTITY => Some(Arc::new(
            docking_connector::DockingConnectorBlockEntity::new(position),
        )),
        linked_receiver::DIRECTIONAL => Some(Arc::new(
            linked_receiver::LinkedReceiverBlockEntity::new(linked_receiver::DIRECTIONAL, position),
        )),
        linked_receiver::MODULATING => Some(Arc::new(
            linked_receiver::LinkedReceiverBlockEntity::new(linked_receiver::MODULATING, position),
        )),
        redstone::INDUCTOR => Some(Arc::new(redstone::SimulatedDiodeBlockEntity::new(
            redstone::INDUCTOR,
            position,
        ))),
        redstone::ACCUMULATOR => Some(Arc::new(redstone::SimulatedDiodeBlockEntity::new(
            redstone::ACCUMULATOR,
            position,
        ))),
        steering_wheel::ENTITY => Some(Arc::new(steering_wheel::SteeringWheelBlockEntity::new(
            position,
        ))),
        sensor::ALTITUDE => Some(Arc::new(sensor::AltitudeSensorBlockEntity::new(position))),
        sensor::VELOCITY => Some(Arc::new(sensor::VelocitySensorBlockEntity::new(position))),
        sensor::GIMBAL => Some(Arc::new(sensor::GimbalSensorBlockEntity::new(position))),
        rope::CONNECTOR_ENTITY => Some(Arc::new(rope::RopeConnectorBlockEntity::new(position))),
        rope::WINCH_ENTITY => Some(Arc::new(rope::RopeWinchBlockEntity::new(position))),
        _ => None,
    }
}

/// The same from the NBT a chunk or a move kept of it.
#[expect(clippy::too_many_lines)]
pub(crate) fn block_entity_from_nbt(
    kind: &str,
    nbt: &pumpkin_nbt::compound::NbtCompound,
    position: pumpkin_util::math::position::BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        spring::ENTITY => Some(Arc::new(
            <spring::SpringBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        magnet::ENTITY => Some(Arc::new(
            <magnet::RedstoneMagnetBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        portable_engine::ENTITY => Some(Arc::new(
            <portable_engine::PortableEngineBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        throttle_lever::ENTITY => Some(Arc::new(
            <throttle_lever::ThrottleLeverBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        auger::ENTITY => Some(Arc::new(
            <auger::AugerShaftBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        laser::POINTER => Some(Arc::new(laser::LaserBlockEntity::read(
            laser::POINTER,
            nbt,
            position,
        ))),
        laser::SENSOR_ENTITY => Some(Arc::new(laser::LaserBlockEntity::read(
            laser::SENSOR_ENTITY,
            nbt,
            position,
        ))),
        laser::OPTICAL => Some(Arc::new(laser::LaserBlockEntity::read(
            laser::OPTICAL,
            nbt,
            position,
        ))),
        nav_table::ENTITY => Some(Arc::new(nav_table::NavTableBlockEntity::read(
            nbt, position,
        ))),
        typewriter::ENTITY => Some(Arc::new(typewriter::LinkedTypewriterBlockEntity::read(
            nbt, position,
        ))),
        torsion_spring::ENTITY => Some(Arc::new(torsion_spring::TorsionSpringBlockEntity::read(
            nbt, position,
        ))),
        analog_transmission::ENTITY => Some(Arc::new(
            analog_transmission::AnalogTransmissionBlockEntity::read(nbt, position),
        )),
        merging_glue::ENTITY => Some(Arc::new(
            <merging_glue::MergingGlueBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        swivel_bearing::ENTITY => Some(Arc::new(swivel_bearing::SwivelBearingBlockEntity::read(
            nbt, position,
        ))),
        swivel_bearing::PLATE_ENTITY => Some(Arc::new(
            <swivel_bearing::SwivelPlateBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        docking_connector::ENTITY => Some(Arc::new(
            <docking_connector::DockingConnectorBlockEntity as BlockEntity>::from_nbt(
                nbt, position,
            ),
        )),
        nameplate::ENTITY => Some(Arc::new(
            <nameplate::NameplateBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        linked_receiver::DIRECTIONAL => {
            Some(Arc::new(linked_receiver::LinkedReceiverBlockEntity::read(
                linked_receiver::DIRECTIONAL,
                nbt,
                position,
            )))
        }
        linked_receiver::MODULATING => {
            Some(Arc::new(linked_receiver::LinkedReceiverBlockEntity::read(
                linked_receiver::MODULATING,
                nbt,
                position,
            )))
        }
        redstone::INDUCTOR => Some(Arc::new(redstone::SimulatedDiodeBlockEntity::read(
            redstone::INDUCTOR,
            nbt,
            position,
        ))),
        redstone::ACCUMULATOR => Some(Arc::new(redstone::SimulatedDiodeBlockEntity::read(
            redstone::ACCUMULATOR,
            nbt,
            position,
        ))),
        steering_wheel::ENTITY => Some(Arc::new(
            <steering_wheel::SteeringWheelBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        sensor::ALTITUDE => Some(Arc::new(
            <sensor::AltitudeSensorBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        sensor::VELOCITY => Some(Arc::new(
            <sensor::VelocitySensorBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        sensor::GIMBAL => Some(Arc::new(
            <sensor::GimbalSensorBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        rope::CONNECTOR_ENTITY => Some(Arc::new(
            <rope::RopeConnectorBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        rope::WINCH_ENTITY => Some(Arc::new(
            <rope::RopeWinchBlockEntity as BlockEntity>::from_nbt(nbt, position),
        )),
        _ => None,
    }
}
