#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_move_vehicle(&self, player: &Arc<Player>, packet: &SMoveVehicle) {
        // A movement packet was received this tick — tracked for SClientTickEnd zeroing.
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);
        let entity = player.get_entity();
        let last_pos = entity.pos.load();
        let pos = Vector3::new(packet.x, packet.y, packet.z);
        let vehicle = entity.get_vehicle();
        if let Some(vehicle) = &vehicle {
            // Contraptions are moved by the server/controller, never by a seated passenger.
            if vehicle
                .cast_any()
                .is::<crate::mods::create::contraption::entity::ControlledContraptionEntity>()
            {
                return;
            }
            let vehicle_entity = vehicle.get_entity();
            let old_pos = vehicle_entity.pos.load();
            let old_y = old_pos.y;
            vehicle_entity.set_pos(pos);
            vehicle_entity.set_rotation(packet.yaw, packet.pitch);
            vehicle_entity
                .on_ground
                .store(packet.on_ground, Ordering::Relaxed);
            if let Some(living) = vehicle.get_living_entity() {
                living.fall(vehicle.as_ref(), pos.y - old_y, packet.on_ground, false);
            }
        }
        entity.set_pos(pos);
        let distance = last_pos.squared_distance_to_vec(&pos).sqrt();
        let cm = (distance * 100.0).round() as i32;
        if cm > 0 {
            let stat = player.get_movement_statistic();
            player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Custom,
                stat as i32,
                cm,
            );
        }
        chunker::update_position(player);
    }
}
