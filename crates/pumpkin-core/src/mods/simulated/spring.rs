//! Simulated's spring: a link between two blocks, in the world or on
//! contraptions, that holds them a set length apart.
//!
//! The client picks both ends and says so, and the server places the pair,
//! each spring facing the other. What the springs then do to the sub-levels
//! is the physics' (`pumpkin_sublevel::Spring`), fed every tick from what
//! the springs here remember (`World::tick_springs`). `S:` is
//! `dev.simulated_team.simulated.content.blocks.spring`.

use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::RGBColor;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs, UseWithItemArgs,
    block_drops,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::glue::play_named_sound;
use crate::mods::is_item;
use crate::mods::packets::read_block_pos;
use crate::world::World;
use crate::world::loot::LootContextParameters;
use pumpkin_data::sound::SoundCategory;

/// The block, as the clients name it.
const BLOCK: &str = "simulated:spring";
/// The block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:spring";
/// The item, as the clients name it.
const ITEM: &str = "simulated:spring";
/// The tag of the items that change a spring's length.
const ADJUSTER: &str = "simulated:spring_adjuster";

/// `S:SpringItemHandler.MAX_LENGTH`: the longest a spring rests, and how
/// far apart its ends may be placed.
pub const MAX_LENGTH: f64 = 9.0;
/// `S:PlaceSpringPacket.handle`: `canInteractWithBlock(childRelative, 4)`.
const LINK_REACH: f64 = 4.0;
/// `S:SpringBlockEntity.TIME_TO_SNAP`: how long a spring must be stretched
/// past its snapping distance before it snaps.
const TIME_TO_SNAP: f64 = 0.75;
/// `S:SpringBlockEntity.tick`: how many ticks a spring waits for a partner
/// that is not there before it gives up.
const TICKS_WITHOUT_PARTNER: u32 = 20;
/// `S:SpringBlock.getCenter`: how far short of its block's middle, towards
/// what it is fastened to, a spring's seat is.
const SEAT_BACK: f64 = 0.25;
/// `S:SpringBlock.tryAdjustSpring`: what one use of the adjuster changes.
const LENGTH_STEP: f64 = 0.25;

/// `S:SimColors`: the length messages' colours.
const SUCCESS_LIME: RGBColor = RGBColor {
    red: 158,
    green: 222,
    blue: 115,
};
const NUH_UH_RED: RGBColor = RGBColor {
    red: 255,
    green: 113,
    blue: 113,
};

/// How many springs are loaded; none means the tick has nothing to do.
static LOADED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether any spring is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(std::sync::atomic::Ordering::Relaxed) > 0
}

/// Simulated's `SpringBlock`, a `WrenchableDirectionalBlock`.
pub struct SpringBlock;

impl BlockMetadata for SpringBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[BLOCK])
    }
}

impl BlockBehaviour for SpringBlock {
    /// `canSurvive`: what the spring is fastened to has a sturdy face.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        attached(
            args.block_accessor,
            args.position,
            facing(args.state.id).unwrap_or(BlockDirection::North),
        )
    }

    /// `updateShape`: without what it was fastened to, the spring goes.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let points = facing(args.state_id).unwrap_or(BlockDirection::North);
        if args.direction == points.opposite() && !attached(args.world, args.position, points) {
            Block::AIR.default_state.id
        } else {
            args.state_id
        }
    }

    /// Create's `WrenchItem.useOn`, which comes before the block, and
    /// Simulated's `rightClickBlock` for the adjuster.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if is_item(args.item_stack, "create:wrench") {
            if !args.player.may_build() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            let state = args.world.get_block_state_id(args.position);
            return if args.player.get_entity().is_sneaking() {
                wrenched_off(
                    args.world,
                    args.player,
                    args.block,
                    args.position,
                    args.item_stack,
                )
            } else {
                wrenched(args.world, args.position, state)
            };
        }
        if mods::item_has_tag(args.item_stack.item, ADJUSTER)
            && let Some(entity) = args.world.spring_at(args.position)
            && let Some(spring) = SpringBlockEntity::of(&entity)
        {
            return adjust(args.world, spring, args.player);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Simulated's `SpringItem`: the client does the placing, through
/// `simulated:place_spring`.
pub struct SpringItem;

impl ItemMetadata for SpringItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("simulated", &[ITEM])
    }
}

impl ItemBehaviour for SpringItem {
    /// `useItemOn` places nothing itself, and the item is no block item,
    /// whatever it is named after.
    fn use_on_block(
        &self,
        _item: &mut ItemStack,
        _player: &Player,
        _location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        BlockActionResult::Fail
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// What a spring remembers, all of it `S:SpringBlockEntity`'s fields.
#[derive(Default)]
struct SpringData {
    /// `isController`: of two springs on sub-levels, the one that works.
    controller: bool,
    /// `desiredLength`, which the spring falls short of by a three quarters.
    desired_length: f64,
    /// `partnerPos` and `partnerSubLevel`: the other spring, where it is
    /// in its own level, and the sub-level it is on, if any.
    partner: Option<(BlockPos, Option<Uuid>)>,
    /// `ticksWithoutPartner`: the ticks the other spring has been missing.
    ticks_without_partner: u32,
    /// `snappingTime`: for how long the spring has been stretched past its
    /// snapping distance.
    snapping_time: f64,
}

/// Simulated's `SpringBlockEntity`.
pub struct SpringBlockEntity {
    position: BlockPos,
    data: Mutex<SpringData>,
}

impl SpringBlockEntity {
    /// A fresh spring at `position`, as placing one leaves it.
    pub fn new(position: BlockPos) -> Self {
        LOADED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            position,
            data: Mutex::new(SpringData::default()),
        }
    }

    /// The spring behind `entity`, if it is one.
    pub fn of(entity: &Arc<dyn BlockEntity>) -> Option<&Self> {
        entity.as_any().downcast_ref()
    }

    fn data(&self) -> MutexGuard<'_, SpringData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `isController`.
    #[must_use]
    pub fn is_controller(&self) -> bool {
        self.data().controller
    }

    pub fn set_controller(&self, controller: bool) {
        self.data().controller = controller;
    }

    /// `desiredLength`.
    #[must_use]
    pub fn desired_length(&self) -> f64 {
        self.data().desired_length
    }

    pub fn set_desired_length(&self, desired_length: f64) {
        self.data().desired_length = desired_length;
    }

    /// `partnerPos` and `partnerSubLevel`.
    #[must_use]
    pub fn partner(&self) -> Option<(BlockPos, Option<Uuid>)> {
        self.data().partner
    }

    /// `setPartnerPos`.
    pub fn set_partner(&self, partner: (BlockPos, Option<Uuid>)) {
        self.data().partner = Some(partner);
    }

    /// `ticksWithoutPartner`.
    #[must_use]
    pub fn ticks_without_partner(&self) -> u32 {
        self.data().ticks_without_partner
    }

    /// `snappingTime`.
    #[must_use]
    pub fn snapping_time(&self) -> f64 {
        self.data().snapping_time
    }

    pub fn set_snapping_time(&self, snapping_time: f64) {
        self.data().snapping_time = snapping_time;
    }

    /// `getCenter`: the middle of the spring's block, which points
    /// `facing` out of what it is fastened to, a quarter of a block back
    /// towards that.
    #[must_use]
    pub fn centre(&self, facing: BlockDirection) -> Vector3<f64> {
        let back = facing.opposite().to_offset();
        self.position.to_centered_f64()
            + Vector3::new(
                f64::from(back.x) * SEAT_BACK,
                f64::from(back.y) * SEAT_BACK,
                f64::from(back.z) * SEAT_BACK,
            )
    }
}

impl Drop for SpringBlockEntity {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl BlockEntity for SpringBlockEntity {
    /// `write`: what the client draws the spring by, and all the server
    /// keeps.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.data();
        nbt.put_bool("Controller", data.controller);
        nbt.put_double("DesiredLength", data.desired_length);
        if let Some((partner, on)) = data.partner {
            if let Some(on) = on {
                nbt.put_uuid("GoalSubLevel", on);
            }
            nbt.put_long("Goal", partner.as_long());
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let partner = nbt
            .get_long("Goal")
            .map(|goal| (BlockPos::from_i64(goal), nbt.get_uuid("GoalSubLevel")));
        let spring = Self::new(position);
        let mut data = spring.data();
        data.controller = nbt.get_bool("Controller").unwrap_or(false);
        data.desired_length = nbt.get_double("DesiredLength").unwrap_or(0.0);
        data.partner = partner;
        drop(data);
        spring
    }

    /// `tick`: a spring stretched for too long snaps, and one without its
    /// other end goes too.
    fn tick(&self, world: &Arc<World>) {
        if self.snapping_time() > TIME_TO_SNAP {
            world.break_block(&self.position, None, BlockFlags::NOTIFY_ALL);
        }
        let Some((partner, _)) = self.partner() else {
            world.break_block(&self.position, None, BlockFlags::NOTIFY_ALL);
            return;
        };
        if !world.spring_partner_loaded(&partner) {
            return;
        }
        let gone = {
            let mut data = self.data();
            let before = data.ticks_without_partner;
            data.ticks_without_partner = before.saturating_add(1);
            if world.spring_at(&partner).is_some() {
                data.ticks_without_partner = 0;
                false
            } else {
                before > TICKS_WITHOUT_PARTNER
            }
        };
        if gone {
            world.break_block(&self.position, None, BlockFlags::NOTIFY_ALL);
        }
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn get_id(&self) -> u32 {
        u32::from(pumpkin_data::mods::block_entity_type_id(ENTITY).unwrap_or(0))
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `remove`: a spring takes its other end with it. An assembly moves
    /// springs without breaking them, so it never comes here.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let partner = self.data().partner.take();
        if let Some((partner, _)) = partner {
            world.break_block(
                &partner,
                None,
                BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
            );
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The way a spring points, out of what it is fastened to.
#[must_use]
pub fn facing(state: BlockStateId) -> Option<BlockDirection> {
    let name = mods::state_prop(state, "facing")?;
    BlockDirection::all()
        .into_iter()
        .find(|direction| direction_name(*direction) == name)
}

/// `SpringBlock.Size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    /// The size the `size` property of `state` names.
    #[must_use]
    pub fn of(state: BlockStateId) -> Option<Self> {
        match mods::state_prop(state, "size")? {
            "small" => Some(Self::Small),
            "medium" => Some(Self::Medium),
            "large" => Some(Self::Large),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    /// `cycle`.
    const fn cycle(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium => Self::Large,
            Self::Large => Self::Small,
        }
    }
}

/// The spring's state that points `facing` and is of `size`.
fn state_of(block: &Block, facing: BlockDirection, size: Size) -> Option<&'static BlockState> {
    mods::state_with(
        block,
        &[("facing", direction_name(facing)), ("size", size.name())],
    )
}

/// `SpringBlock.canAttach`: the block behind the spring, the way it points
/// away from, has a sturdy face.
fn attached(
    world: &dyn pumpkin_world::world::BlockAccessor,
    spring: &BlockPos,
    points: BlockDirection,
) -> bool {
    world
        .get_block_state(&spring.offset(points.opposite().to_offset()))
        .is_side_solid(points)
}

/// `IWrenchable.onWrenched`: the wrench turns both springs' size over.
fn wrenched(world: &Arc<World>, position: &BlockPos, state: BlockStateId) -> BlockActionResult {
    let Some(spring) = world.spring_at(position) else {
        return BlockActionResult::SuccessServer;
    };
    let Some(spring) = SpringBlockEntity::of(&spring) else {
        return BlockActionResult::SuccessServer;
    };
    let Some((partner_position, _)) = spring.partner() else {
        return BlockActionResult::SuccessServer;
    };
    if world.spring_at(&partner_position).is_none() {
        return BlockActionResult::SuccessServer;
    }
    let partner_state = world.get_block_state_id(&partner_position);
    let Some((points, size)) = facing(state).zip(Size::of(state)) else {
        return BlockActionResult::SuccessServer;
    };
    let Some((partner_points, _)) = facing(partner_state).zip(Size::of(partner_state)) else {
        return BlockActionResult::SuccessServer;
    };
    let size = size.cycle();
    let (Some(now), Some(partner_now)) = (
        state_of(Block::from_state_id(state), points, size),
        state_of(Block::from_state_id(partner_state), partner_points, size),
    ) else {
        return BlockActionResult::SuccessServer;
    };
    world.set_block_state(position, now.id, BlockFlags::NOTIFY_ALL);
    world.set_block_state(&partner_position, partner_now.id, BlockFlags::NOTIFY_ALL);
    play_named_sound(
        world,
        "create:wrench_rotate",
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        1.0,
        rand::random::<f32>() + 0.5,
        None,
    );
    BlockActionResult::SuccessServer
}

/// `IWrenchable.onSneakWrenched`: the wrench takes the spring off into the
/// player's inventory.
fn wrenched_off(
    world: &Arc<World>,
    player: &Arc<Player>,
    block: &Block,
    position: &BlockPos,
    tool: &ItemStack,
) -> BlockActionResult {
    let state = world.get_block_state_id(position);
    // `break_block` asks the plugins as the `BreakEvent` does, and takes
    // the other spring with this one.
    if world
        .break_block(
            position,
            Some(player),
            BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
        )
        .is_none()
    {
        return BlockActionResult::SuccessServer;
    }
    if !player.is_creative() {
        let params = LootContextParameters {
            tool: Some(tool.clone()),
            block_state: Some(state.to_state()),
            position: Some(position.to_f64()),
            killed_by_player: Some(true),
            ..Default::default()
        };
        for stack in block_drops(world, block, &params) {
            offer_or_drop_stack(player.as_ref(), stack);
        }
    }
    play_named_sound(
        world,
        "create:wrench_remove",
        SoundCategory::Blocks,
        &position.to_centered_f64(),
        1.0,
        rand::random::<f32>() * 0.5 + 0.5,
        None,
    );
    BlockActionResult::SuccessServer
}

/// `SpringBlock.tryAdjustSpring`, on the spring `spring`.
fn adjust(world: &Arc<World>, spring: &SpringBlockEntity, player: &Player) -> BlockActionResult {
    let Some((partner, _)) = spring.partner() else {
        return BlockActionResult::Consume;
    };
    let position = spring.get_position();
    let current = world.apart(&position, &partner) + 1.0;
    let delta = if player.get_entity().is_sneaking() {
        -LENGTH_STEP
    } else {
        LENGTH_STEP
    };
    match adjusted_length(spring.desired_length(), delta, current) {
        Ok(length) => {
            spring.set_desired_length(length);
            world.sync_spring(spring);
            if let Some(entity) = world.spring_at(&partner)
                && let Some(partner) = SpringBlockEntity::of(&entity)
            {
                partner.set_desired_length(length);
                world.sync_spring(partner);
            }
            tell_length(player, "new_length", length, SUCCESS_LIME);
            BlockActionResult::SuccessServer
        }
        Err(reason) => {
            tell_length(player, reason.name(), spring.desired_length(), NUH_UH_RED);
            BlockActionResult::Consume
        }
    }
}

/// Why a spring's length stays as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthError {
    MaxLength,
    MinLength,
    TooStretched,
    TooCompressed,
}

impl LengthError {
    /// The translation key's last part, `simulated.spring.<name>`.
    const fn name(self) -> &'static str {
        match self {
            Self::MaxLength => "max_length",
            Self::MinLength => "min_length",
            Self::TooStretched => "too_stretched",
            Self::TooCompressed => "too_compressed",
        }
    }
}

/// `tryChangeLengthOrError`: the length a spring of `length` takes when
/// adjusted by `delta`, where `current` is the squared distance of its
/// ends and one; otherwise, why it stays.
pub fn adjusted_length(length: f64, delta: f64, current: f64) -> Result<f64, LengthError> {
    if delta > 0.0 && length >= MAX_LENGTH {
        return Err(LengthError::MaxLength);
    }
    if delta < 0.0 && length <= 1.0 {
        return Err(LengthError::MinLength);
    }
    let length = (length + delta).clamp(1.0, MAX_LENGTH);
    let length = (length / LENGTH_STEP).round() * LENGTH_STEP;
    if delta < 0.0 && current > length * length * 4.0 {
        return Err(LengthError::TooStretched);
    }
    if delta > 0.0 && current < length * length / 4.0 {
        return Err(LengthError::TooCompressed);
    }
    Ok(length)
}

/// `sendLengthMessage`: the spring's length, and what became of it, on
/// the action bar.
fn tell_length(player: &Player, outcome: &str, length: f64, color: RGBColor) {
    let message = TextComponent::translate(
        format!("simulated.spring.{outcome}"),
        vec![TextComponent::text(format!("{length:.2}"))],
    )
    .color_rgb(color);
    player.send_system_message_raw(&message, true);
}

/// `S:PlaceSpringPacket` (`simulated:place_spring`): the two blocks the
/// player linked, the face a spring goes on each of them, and the hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub hand: Hand,
    pub parent: BlockPos,
    pub child: BlockPos,
    pub parent_facing: BlockDirection,
    pub child_facing: BlockDirection,
}

impl Placement {
    /// The payload as its stream codec writes it: an int, two block
    /// positions, and two directions as their 3D data values.
    #[must_use]
    pub fn read(data: &[u8]) -> Option<Self> {
        let hand = match i32::from_be_bytes(data.get(0..4)?.try_into().ok()?) {
            0 => Hand::Right,
            1 => Hand::Left,
            _ => return None,
        };
        let parent = read_block_pos(data, 4)?;
        let child = read_block_pos(data, 12)?;
        let mut rest: &[u8] = data.get(20..)?;
        let parent_facing = BlockDirection::try_from(VarInt::decode(&mut rest).ok()?.0).ok()?;
        let child_facing = BlockDirection::try_from(VarInt::decode(&mut rest).ok()?.0).ok()?;
        Some(Self {
            hand,
            parent,
            child,
            parent_facing,
            child_facing,
        })
    }
}

/// `S:PlaceSpringPacket.handle`: two springs appear where the player
/// linked them, each tied to the other.
pub fn place(player: &Arc<Player>, data: &[u8]) {
    let Some(placement) = Placement::read(data) else {
        return;
    };
    let world = player.world();
    let parent = placement.parent.offset(placement.parent_facing.to_offset());
    let child = placement.child.offset(placement.child_facing.to_offset());
    if !world.block_within_reach(player, &child, LINK_REACH) {
        return;
    }
    let inventory = player.inventory();
    let spring = inventory.get_stack_in_hand(placement.hand);
    let distance = world.apart(&parent, &child);
    if !is_item(&spring, ITEM) || distance > (MAX_LENGTH + 1.0) * (MAX_LENGTH + 1.0) {
        return;
    }
    if !world.get_block_state(&parent).replaceable() || !world.get_block_state(&child).replaceable()
    {
        return;
    }

    let Some((placed, other)) = link(
        &world,
        &parent,
        &child,
        placement.parent_facing,
        placement.child_facing,
    ) else {
        world.break_block(&parent, Some(player), BlockFlags::NOTIFY_ALL);
        world.break_block(&child, Some(player), BlockFlags::NOTIFY_ALL);
        return;
    };
    let (Some(controller), Some(partner)) = (
        SpringBlockEntity::of(&placed),
        SpringBlockEntity::of(&other),
    ) else {
        return;
    };
    let length = (distance.sqrt() + 1.0).clamp(1.0, MAX_LENGTH);
    controller.set_desired_length(length);
    partner.set_desired_length(length);

    player.increment_stat(StatisticCategory::Used, spring.item.id as i32, 1);
    if !player.is_creative() {
        let mut left = spring;
        left.decrement(1);
        inventory.set_stack_in_hand(placement.hand, left.clone());
        let slot = if matches!(placement.hand, Hand::Right) {
            usize::from(inventory.get_selected_slot())
        } else {
            pumpkin_inventory::player::player_inventory::PlayerInventory::OFF_HAND_SLOT
        };
        player.sync_hand_slot(slot, left);
    }
}

/// `addSpring`, twice over: a spring at `parent` facing `parent_facing`
/// and one at `child` facing `child_facing`, each tied to the other, the
/// first their controller. `None` when either would not go where it
/// belongs.
fn link(
    world: &Arc<World>,
    parent: &BlockPos,
    child: &BlockPos,
    parent_facing: BlockDirection,
    child_facing: BlockDirection,
) -> Option<(Arc<dyn BlockEntity>, Arc<dyn BlockEntity>)> {
    let controller = add_spring(world, parent, child, parent_facing, true);
    let partner = add_spring(world, child, parent, child_facing, false);
    Some((controller?, partner?))
}

/// `addSpring`: a spring at `placed`, facing `facing`, tied to the spring
/// at `other`; `None` when the block would not go there.
fn add_spring(
    world: &Arc<World>,
    placed: &BlockPos,
    other: &BlockPos,
    facing: BlockDirection,
    controller: bool,
) -> Option<Arc<dyn BlockEntity>> {
    let block = Block::from_registry_key(BLOCK)?;
    let state = state_of(block, facing, Size::of(block.default_state.id)?)?;
    // `setBlockAndUpdate` is refused where no chunk is loaded.
    world.set_block_state(placed, state.id, BlockFlags::NOTIFY_ALL);
    if world.get_block_state_id(placed) != state.id {
        return None;
    }
    let entity = world.get_block_entity(placed)?;
    let spring = SpringBlockEntity::of(&entity)?;
    spring.set_controller(controller);
    spring.set_partner((*other, world.sublevel_uuid_at(other)));
    world.sync_spring(spring);
    Some(entity)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A spring of the test profile with `props`.
    fn spring_state(props: &[(&str, &str)]) -> &'static BlockState {
        crate::mods::profile::tests::install_test_profile();
        let block = Block::from_registry_key(BLOCK).expect("spring");
        mods::state_with(block, props).expect("state")
    }

    #[test]
    fn a_spring_keeps_its_pairing_its_length_and_its_controller_in_nbt() {
        let position = BlockPos::new(10, 64, -7);
        let spring = SpringBlockEntity::new(position);
        let on = Uuid::from_u128(0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
        spring.set_controller(true);
        spring.set_desired_length(3.75);
        spring.set_partner((BlockPos::new(1_280_000, 128, 5), Some(on)));

        let mut nbt = NbtCompound::new();
        spring.write_nbt(&mut nbt);
        assert_eq!(nbt.get_bool("Controller"), Some(true));
        assert_eq!(nbt.get_double("DesiredLength"), Some(3.75));
        assert_eq!(nbt.get_uuid("GoalSubLevel"), Some(on));
        assert_eq!(
            nbt.get_long("Goal"),
            Some(BlockPos::new(1_280_000, 128, 5).as_long())
        );

        let read = SpringBlockEntity::from_nbt(&nbt, position);
        assert_eq!(read.get_position(), position);
        assert!(read.is_controller());
        assert_eq!(read.desired_length(), 3.75);
        assert_eq!(
            read.partner(),
            Some((BlockPos::new(1_280_000, 128, 5), Some(on)))
        );
        // A spring in the world says nothing of a sub-level.
        let read = SpringBlockEntity::from_nbt(&NbtCompound::new(), position);
        assert_eq!(read.partner(), None);
    }

    #[test]
    fn a_spring_is_seated_a_quarter_of_a_block_back_from_its_blocks_middle() {
        let state = spring_state(&[("facing", "east"), ("size", "large")]);
        assert_eq!(facing(state.id), Some(BlockDirection::East));
        assert_eq!(Size::of(state.id), Some(Size::Large));
        let spring = SpringBlockEntity::new(BlockPos::new(10, 64, -7));
        let centre = spring.centre(BlockDirection::East);
        assert_eq!((centre.x, centre.y, centre.z), (10.25, 64.5, -6.5));
        assert_eq!(Size::Large.cycle(), Size::Small);
    }

    #[test]
    fn a_springs_length_moves_in_quarters_within_its_limits() {
        // Nothing longer than 9, nothing shorter than 1, and each change a
        // quarter: a spring at 5.4 rounds to the quarter it passes.
        assert_eq!(
            adjusted_length(9.0, 0.25, 25.0),
            Err(LengthError::MaxLength)
        );
        assert_eq!(
            adjusted_length(1.0, -0.25, 1.0),
            Err(LengthError::MinLength)
        );
        assert_eq!(adjusted_length(5.4, 0.25, 25.0), Ok(5.75));
        assert_eq!(adjusted_length(5.4, -0.25, 25.0), Ok(5.25));
        // Shortening a spring whose ends are more than twice as far apart
        // as it would rest is refused, as is lengthening a compressed one.
        assert_eq!(
            adjusted_length(5.0, -0.25, 121.0),
            Err(LengthError::TooStretched)
        );
        assert_eq!(
            adjusted_length(5.0, 0.25, 1.0),
            Err(LengthError::TooCompressed)
        );
    }

    #[test]
    fn a_placement_reads_hand_positions_and_faces() {
        let mut data = Vec::new();
        data.extend_from_slice(&1i32.to_be_bytes());
        let parent = BlockPos(Vector3::new(-3, 70, 1_000_003));
        let child = BlockPos(Vector3::new(5, 71, -2));
        data.extend_from_slice(&parent.as_long().to_be_bytes());
        data.extend_from_slice(&child.as_long().to_be_bytes());
        // Two-byte varints, as a protocol lib may well write them: north
        // (2) and up (1).
        data.extend_from_slice(&[0x82, 0x00, 0x81, 0x00]);
        assert_eq!(
            Placement::read(&data),
            Some(Placement {
                hand: Hand::Left,
                parent,
                child,
                parent_facing: BlockDirection::North,
                child_facing: BlockDirection::Up,
            })
        );
        // A hand that does not exist, or a cut payload, places nothing.
        data[..4].copy_from_slice(&7i32.to_be_bytes());
        assert_eq!(Placement::read(&data), None);
        assert_eq!(Placement::read(&data[..21]), None);
    }
}
