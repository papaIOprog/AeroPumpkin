#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    /// Vanilla `handleAcceptTeleportPacket`: the confirmation of the
    /// teleport the server is waiting for places the player where it asked;
    /// a confirmation of any other teleport is ignored.
    pub fn handle_confirm_teleport(&self, player: &Player, confirm_teleport: &SConfirmTeleport) {
        let mut awaiting_teleport = player
            .awaiting_teleport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((id, position)) = awaiting_teleport.as_ref()
            && id == &confirm_teleport.teleport_id
        {
            // We should set the position now to what we requested in the teleport packet.
            // This may fix issues when the client sends the position while being teleported.
            player.get_entity().set_pos(*position);
            *awaiting_teleport = None;
        }
    }
}
