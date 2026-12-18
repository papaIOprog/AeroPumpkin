//! Simulated's throttle lever: a lever whose handle sets a signal from 0 to
//! 15 while the player holds it and moves the view.
//!
//! The client owns the drag and sends each signal it settles on. The server
//! keeps the signal, lets its neighbours know a moment after a change, and
//! the wrench swaps which end of the handle is 15.
//! `S:` is `dev.simulated_team.simulated.content.blocks.throttle_lever`.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::block_properties::{AttachFace, HorizontalFacing};
use pumpkin_data::mods;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, EmitsRedstonePowerArgs, GetRedstonePowerArgs,
    GetStateForNeighborUpdateArgs, OnPlaceArgs, UseWithItemArgs,
    blocks::abstract_wall_mounting::WallMountedBlock,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::wrench;
use crate::mods::packets::read_block_pos;
use crate::world::World;

/// The lever's block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:throttle_lever";

/// `S:ThrottleLeverSignalPacket`: the signal the player's drag settled on.
pub const SIGNAL: &str = "simulated:throttle_lever_signal";

/// `BlockHoldInteraction.inInteractionRange(player, pos, 4)`: how much
/// further than their reach a player may still hold a lever.
const HOLD_REACH_BUFFER: f64 = 4.0;

/// `ThrottleLeverBlockEntity.setSignal`: the ticks the neighbours wait for
/// after a signal arrived.
const SET_CHANGE_TIMER: i32 = 2;

/// What the lever remembers: the signal it gives, the ticks left before its
/// neighbours hear of the last change, and the block it hangs on, as its
/// state said when it last ticked.
struct LeverData {
    signal: i32,
    change_timer: i32,
    attached: Option<BlockDirection>,
}

/// `ThrottleLeverBlock.getConnectedDirection`: floor levers stand on the
/// block below, ceiling ones hang from the block above, and the others come
/// out of the block they face.
pub(crate) fn connected(state: BlockStateId) -> Option<BlockDirection> {
    match mods::state_prop(state, "face")? {
        "floor" => Some(BlockDirection::Up),
        "ceiling" => Some(BlockDirection::Down),
        _ => crate::mods::simulated::directional_axis::facing(state),
    }
}

/// Whether the lever's handle is the other way round.
fn inverted(state: BlockStateId) -> bool {
    mods::state_prop(state, "inverted") == Some("true")
}

/// Tells the lever's neighbours, and the block it is attached to, that its
/// signal may have changed: `ThrottleLeverBlock.updateNeighbors`.
fn update_neighbors(world: &Arc<World>, position: &BlockPos, state: BlockStateId) {
    world.update_neighbors(position, None);
    if let Some(connected) = connected(state) {
        world.update_neighbors(&position.offset(connected.opposite().to_offset()), None);
    }
}

/// Simulated's `ThrottleLeverBlock`, a `FaceAttachedHorizontalDirectionalBlock`.
pub struct ThrottleLeverBlock;

impl BlockMetadata for ThrottleLeverBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &["simulated:throttle_lever"])
    }
}

impl BlockBehaviour for ThrottleLeverBlock {
    /// `getStateForPlacement`: on the face the player clicked, looking out
    /// of a wall and the player's way on the floor or the ceiling.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let (face, facing) = Self::get_placement_face(self, args.player, args.direction);
        let face = match face {
            AttachFace::Floor => "floor",
            AttachFace::Ceiling => "ceiling",
            AttachFace::Wall => "wall",
        };
        let facing = match facing {
            HorizontalFacing::North => "north",
            HorizontalFacing::South => "south",
            HorizontalFacing::West => "west",
            HorizontalFacing::East => "east",
        };
        mods::state_with(
            args.block,
            &[("face", face), ("facing", facing), ("inverted", "false")],
        )
        .map_or(args.block.default_state.id, |state| state.id)
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let direction = args
            .direction
            .unwrap_or_else(|| connected(args.state.id).unwrap_or(BlockDirection::Down));
        WallMountedBlock::can_place_at(self, args.block_accessor, args.position, direction)
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        WallMountedBlock::get_state_for_neighbor_update(self, args)
    }

    /// `onWrenched`: the handle's ends swap, and the signal stays where it
    /// was only as the other number.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            // The drag is the client's; the server has nothing to do.
            return BlockActionResult::Consume;
        }
        if args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        if !args.player.may_build() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let state = args.world.get_block_state_id(args.position);
        let signal = i32::from(signal_of(args.world, args.position).unwrap_or(0));
        // `setSignal` reads the handle's way from the turned block, so the
        // number it takes is the old one read the old way round.
        let kept = if inverted(state) { 15 - signal } else { signal };
        let flipped = if inverted(state) { "false" } else { "true" };
        let Some(entity) = args.world.get_block_entity(args.position) else {
            return BlockActionResult::SuccessServer;
        };
        let Some(lever) = ThrottleLeverBlockEntity::of(&entity) else {
            return BlockActionResult::SuccessServer;
        };
        if let Some(next) =
            crate::mods::simulated::directional_axis::with(args.block, state, "inverted", flipped)
        {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        }
        // `setSignal` on the turned block.
        lever.set_signal(args.world, kept);
        BlockActionResult::SuccessServer
    }

    /// `isSignalSource`.
    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    /// `getSignal`: the signal the lever gives, on every side.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        signal_of(args.world, args.position).unwrap_or(0)
    }

    /// `getDirectSignal`: only the block the lever is attached to.
    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if connected(args.state.id) == Some(args.direction) {
            self.get_weak_redstone_power(args)
        } else {
            0
        }
    }
}

impl WallMountedBlock for ThrottleLeverBlock {
    fn get_direction(&self, state_id: BlockStateId, _block: &Block) -> BlockDirection {
        connected(state_id).unwrap_or(BlockDirection::Up)
    }
}

/// `getSignal`: what the lever's block entity remembers.
fn signal_of(world: &World, position: &BlockPos) -> Option<u8> {
    let entity = world.get_block_entity(position)?;
    ThrottleLeverBlockEntity::of(&entity).map(ThrottleLeverBlockEntity::signal)
}

/// Simulated's `ThrottleLeverBlockEntity`.
pub struct ThrottleLeverBlockEntity {
    position: BlockPos,
    data: Mutex<LeverData>,
}

impl ThrottleLeverBlockEntity {
    /// A fresh lever at `position`, as placing one leaves it.
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(LeverData {
                signal: 0,
                change_timer: 0,
                attached: None,
            }),
        }
    }

    /// The lever behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn lock(&self) -> MutexGuard<'_, LeverData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getState`: the signal the lever gives.
    fn signal(&self) -> u8 {
        u8::try_from(self.lock().signal.clamp(0, 15)).unwrap_or(0)
    }

    /// `setSignal`: the signal `signal` stands for, by which way round the
    /// handle is; the neighbours hear of it two ticks later.
    fn set_signal(&self, world: &Arc<World>, signal: i32) {
        let state = world.get_block_state_id(&self.position);
        let mut data = self.lock();
        data.signal = if inverted(state) { 15 - signal } else { signal };
        data.change_timer = SET_CHANGE_TIMER;
        drop(data);
        world.play_sound_fine(
            Sound::BlockLeverClick,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            0.2,
            0.25 + (f32::from(signal.clamp(0, 15) as u8) + 5.0) / 15.0 * 0.5,
        );
        self.sync(world);
    }

    /// `sendData`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl BlockEntity for ThrottleLeverBlockEntity {
    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_int("State", data.signal);
        nbt.put_int("ChangeTimer", data.change_timer);
    }

    /// `read`.
    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let lever = Self::new(position);
        let mut data = lever.lock();
        data.signal = nbt.get_int("State").unwrap_or(0);
        data.change_timer = nbt.get_int("ChangeTimer").unwrap_or(0);
        drop(data);
        lever
    }

    /// `tick`: once the time since the last change is up, the neighbours hear
    /// of the signal.
    fn tick(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let expired = {
            let mut data = self.lock();
            data.attached = connected(state);
            if data.change_timer > 0 {
                data.change_timer -= 1;
                data.change_timer == 0
            } else {
                false
            }
        };
        if expired {
            update_neighbors(world, &self.position, state);
        }
    }

    /// `onRemove`: a lever that gave a signal takes it from its neighbours
    /// and from the block it hangs on.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let (signal, attached) = {
            let data = self.lock();
            (data.signal, data.attached)
        };
        if signal != 0 {
            world.update_neighbors(position, None);
            if let Some(attached) = attached {
                world.update_neighbors(&position.offset(attached.opposite().to_offset()), None);
            }
        }
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `sendData`: the client draws the handle by the signal.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `S:ThrottleLeverSignalPacket` (`simulated:throttle_lever_signal`): the
/// lever, then the signal, a four-byte int. A player within their reach and a
/// little more of the lever sets it.
pub fn set_signal(player: &Arc<Player>, data: &[u8]) {
    let (Some(position), Some(signal)) = (
        read_block_pos(data, 0),
        data.get(8..12)
            .and_then(|bytes| bytes.try_into().ok())
            .map(i32::from_be_bytes),
    ) else {
        return;
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position()) {
        return;
    }
    let centre = position.0.to_f64() + Vector3::new(0.5, 0.5, 0.5);
    let reach = player.block_interaction_range() + HOLD_REACH_BUFFER;
    if player.eye_position().squared_distance_to_vec(&centre) >= reach * reach {
        return;
    }
    let Some(entity) = world.get_block_entity(&position) else {
        return;
    };
    let Some(lever) = ThrottleLeverBlockEntity::of(&entity) else {
        return;
    };
    lever.set_signal(&world, signal.clamp(0, 15));
}
