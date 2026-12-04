//! Create's value settings: what a player picks in a block's value box or
//! settings screen.
//!
//! It arrives as `C:ValueSettingsPacket`, and the block's behaviour keeps
//! it, usually in its block entity. `C:` is
//! `com.simibubi.create.foundation.blockEntity.behaviour`.

use std::sync::Arc;

use pumpkin_data::BlockDirection;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::{GameMode, Hand};

use crate::entity::player::Player;
use crate::mods::packets::{read_block_pos, read_vector};

/// `C:BlockEntityConfigurationPacket.maxRange`: how far past their reach a
/// player may set a value.
const REACH: f64 = 20.0;

/// A row of a value board, and the value set on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValueSettings {
    pub row: i32,
    pub value: i32,
}

/// `C:ValueSettingsPacket` (`create:value_settings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValueSettingsPacket {
    pub position: BlockPos,
    pub settings: ValueSettings,
    /// The face the value box was used on.
    pub side: BlockDirection,
    pub ctrl_down: bool,
    /// Which of the block entity's values, counted from zero.
    pub behaviour: i32,
    /// The hand of a tap on the value box, which is `onShortInteract` and
    /// not a value (`ValueSettingsClient` sends the packet with it).
    pub hand: Option<Hand>,
}

/// A `VarInt` read off the front of `rest`, which moves past it.
fn var_int(rest: &mut &[u8]) -> Option<i32> {
    Some(VarInt::decode(rest).ok()?.0)
}

impl ValueSettingsPacket {
    /// The payload as its stream codec writes it: a block position, the row
    /// and the value, the hand, a hit result, the face, whether ctrl was
    /// held, and the value's number. `None` when the bytes are not a packet.
    #[must_use]
    pub fn read(data: &[u8]) -> Option<Self> {
        let position = read_block_pos(data, 0)?;
        let mut rest: &[u8] = data.get(8..)?;
        let row = var_int(&mut rest)?;
        let value = var_int(&mut rest)?;
        // `C:CatnipStreamCodecBuilders.nullable`: a flag, then the value;
        // `CatnipStreamCodecs.HAND` is a bool, true for the main hand.
        let (&has_hand, after) = rest.split_first()?;
        rest = after;
        let hand = if has_hand != 0 {
            let (&main, after) = rest.split_first()?;
            rest = after;
            Some(if main != 0 { Hand::Right } else { Hand::Left })
        } else {
            None
        };
        let (&hit, after) = rest.split_first()?;
        rest = after;
        if hit != 0 {
            // `C:CatnipStreamCodecs.BLOCK_HIT_RESULT`: whether it missed,
            // the place, the face, the block, and whether it was inside.
            let (_, after) = rest.split_first()?;
            rest = after;
            let (_, at) = read_vector(rest, 0)?;
            rest = rest.get(at..)?;
            var_int(&mut rest)?;
            rest = rest.get(8..)?;
            let (_, after) = rest.split_first()?;
            rest = after;
        }
        let side = BlockDirection::try_from(var_int(&mut rest)?).ok()?;
        let (&ctrl_down, after) = rest.split_first()?;
        rest = after;
        let behaviour = var_int(&mut rest)?;
        Some(Self {
            position,
            settings: ValueSettings { row, value },
            side,
            ctrl_down: ctrl_down != 0,
            behaviour,
            hand,
        })
    }
}

/// `C:ValueSettingsPacket.handle`: the player set a value on the block at
/// the packet's position, if it is theirs to reach and has a block entity.
pub fn set(player: &Arc<Player>, data: &[u8]) {
    let Some(packet) = ValueSettingsPacket::read(data) else {
        return;
    };
    if player.is_spectator() || player.gamemode.load() == GameMode::Adventure {
        return;
    }
    let world = player.world();
    let position = packet.position;
    if !world.level.is_chunk_loaded(&position.chunk_position())
        || !world.block_within_reach(player, &position, REACH)
        || world.get_block_entity(&position).is_none()
    {
        return;
    }
    let (block, state) = world.get_block_and_state(&position);
    if let Some(hand) = packet.hand {
        world
            .block_registry
            .on_short_interact(block, &position, player, &world, hand, packet.side);
        return;
    }
    world.block_registry.set_value_settings(
        block,
        state.id,
        &position,
        player,
        packet.settings,
        packet.side,
        packet.ctrl_down,
        packet.behaviour,
        &world,
    );
}

/// `C:ValueSettingsBehaviour.playFeedbackSound`: the clicks of a value set.
pub fn feedback_sound(world: &crate::world::World, position: &BlockPos) {
    let at = position.to_centered_f64();
    world.play_sound_fine(
        Sound::EntityItemFrameAddItem,
        SoundCategory::Blocks,
        &at,
        0.25,
        2.0,
    );
    world.play_sound_fine(
        Sound::BlockNoteBlockIronXylophone,
        SoundCategory::Blocks,
        &at,
        0.03,
        1.125,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_protocol::ser::NetworkWriteExt;
    use pumpkin_util::math::vector3::Vector3;

    #[test]
    fn a_value_settings_packet_reads_its_value_face_and_number() {
        let position = BlockPos(Vector3::new(-3, 70, 1_000_003));
        let mut data = Vec::new();
        data.extend_from_slice(&position.as_long().to_be_bytes());
        data.write_var_int(&VarInt(1)).expect("row");
        data.write_var_int(&VarInt(45)).expect("value");
        // No hand, a hit result, the south face, ctrl held, the first value.
        data.push(0);
        data.push(1);
        data.push(1);
        data.extend_from_slice(
            &[
                0.0f64.to_be_bytes(),
                0.5f64.to_be_bytes(),
                1.5f64.to_be_bytes(),
            ]
            .concat(),
        );
        data.write_var_int(&VarInt(3)).expect("face");
        data.extend_from_slice(&BlockPos(Vector3::new(1, 2, 3)).as_long().to_be_bytes());
        data.push(0);
        data.write_var_int(&VarInt(3)).expect("side");
        data.push(1);
        data.write_var_int(&VarInt(0)).expect("behaviour");
        assert_eq!(
            ValueSettingsPacket::read(&data),
            Some(ValueSettingsPacket {
                position,
                settings: ValueSettings { row: 1, value: 45 },
                side: BlockDirection::South,
                ctrl_down: true,
                behaviour: 0,
                hand: None,
            })
        );
        // A hit result left out, and a cut payload.
        let mut shorter = data[..10].to_vec();
        shorter.push(0);
        shorter.push(0);
        shorter.extend_from_slice(&[3, 1, 0]);
        assert_eq!(
            ValueSettingsPacket::read(&shorter).map(|packet| (packet.side, packet.ctrl_down)),
            Some((BlockDirection::South, true))
        );
        assert!(ValueSettingsPacket::read(&data[..data.len() - 1]).is_none());
        // A tap on the value box carries the off hand instead of a value.
        let mut tapped = data[..10].to_vec();
        tapped.extend_from_slice(&[1, 0]);
        tapped.extend_from_slice(&data[11..]);
        assert_eq!(
            ValueSettingsPacket::read(&tapped).map(|packet| packet.hand),
            Some(Some(Hand::Left))
        );
    }
}
