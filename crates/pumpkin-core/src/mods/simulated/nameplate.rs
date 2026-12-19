//! Simulated's nameplates: sixteen colours of a sign-like plate that hangs on
//! a wall or stands in a row, showing a name in a text colour.
//!
//! The leftmost of a row is its controller and holds the name, the colour,
//! the glow and the wax for the row; the others show what it holds.
//! Ported from `S:content.blocks.nameplate` (Create: Aeronautics' Simulated,
//! MIT licensed). `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::dye_color::DyeColor;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::{BlockAccessor, BlockFlags};

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{direction_name, facing_of, set_props};
use crate::mods::create::kinetics::blocks::{is_replaceable, ordered_by_distance};
use crate::mods::create::logistics::inventory::{read_block_pos, write_block_pos};
use crate::mods::packets::read_block_pos as read_packed_block_pos;
use crate::world::World;

/// The nameplates' block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:nameplate";

/// `NameplateChangeNamePacket` (`simulated:nameplate_change_name`): the row's
/// controller, and the name or none.
pub const CHANGE_NAME: &str = "simulated:nameplate_change_name";

/// `NameplateChangeNamePacket.handle`: the name is set on the controller the
/// player names; vanilla checks nothing else, and the screen is within reach.
const NAME_REACH_BUFFER: f64 = 4.0;

/// `NameplateBlock.canSurvive`'s row, the row's controller being `position`.
fn is_same_plate(
    world: &dyn BlockAccessor,
    position: &BlockPos,
    block: &Block,
    facing: BlockDirection,
) -> bool {
    let (other, other_state) = world.get_block_and_state(position);
    other.id == block.id && facing_of(other_state.id) == Some(facing)
}

/// `NameplateBlock.hasBackSupport`: the block behind the plate is not air.
fn has_back_support(
    world: &dyn BlockAccessor,
    facing: BlockDirection,
    position: &BlockPos,
) -> bool {
    !world
        .get_block_state(&position.offset(facing.opposite().to_offset()))
        .is_air()
}

/// `NameplateBlock.canSurvive`: on a block behind it, or beside a plate of
/// its colour and facing on either side.
fn survives(
    world: &dyn BlockAccessor,
    block: &Block,
    state: BlockStateId,
    position: &BlockPos,
) -> bool {
    let Some(facing) = facing_of(state) else {
        return false;
    };
    if has_back_support(world, facing, position) {
        return true;
    }
    let axis = pumpkin_data::block_properties::Axis::Y;
    is_same_plate(
        world,
        &position.offset(facing.clockwise_around(axis).to_offset()),
        block,
        facing,
    ) || is_same_plate(
        world,
        &position.offset(counter_clockwise(facing).to_offset()),
        block,
        facing,
    )
}

/// `Direction.getCounterClockWise` about Y.
const fn counter_clockwise(direction: BlockDirection) -> BlockDirection {
    let axis = pumpkin_data::block_properties::Axis::Y;
    direction
        .clockwise_around(axis)
        .clockwise_around(axis)
        .clockwise_around(axis)
}

/// `NameplateBlock.getPositionState`: `left` when a plate of this colour and
/// facing is on the clockwise side, `right` on the other, `middle` on both.
fn position_state(
    world: &dyn BlockAccessor,
    block: &Block,
    position: &BlockPos,
    facing: BlockDirection,
) -> &'static str {
    let axis = pumpkin_data::block_properties::Axis::Y;
    let left = is_same_plate(
        world,
        &position.offset(facing.clockwise_around(axis).to_offset()),
        block,
        facing,
    );
    let right = is_same_plate(
        world,
        &position.offset(counter_clockwise(facing).to_offset()),
        block,
        facing,
    );
    match (left, right) {
        (true, true) => "middle",
        (true, false) => "right",
        (false, true) => "left",
        (false, false) => "single",
    }
}

/// What a plate remembers: the controller's name, text colour, glow and wax,
/// where its controller is, and the row's width when it is the controller.
struct PlateData {
    glowing: bool,
    waxed: bool,
    text_color: DyeColor,
    name: Option<String>,
    controller_pos: BlockPos,
    supporting_pos: Option<BlockPos>,
    controller: bool,
    controller_width: i32,
}

/// What a plate holds for the client.
#[derive(Clone)]
pub struct PlateInfo {
    pub name: String,
    pub text_color: DyeColor,
    pub glowing: bool,
    pub waxed: bool,
    pub controller_width: i32,
    pub controller: bool,
}

/// Simulated's `NameplateBlockEntity`, one for every colour.
pub struct NameplateBlockEntity {
    position: BlockPos,
    data: Mutex<PlateData>,
    initialized: AtomicBool,
}

impl NameplateBlockEntity {
    /// A fresh plate at `position`, as placing one leaves it: a controller
    /// with nothing in it.
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            initialized: AtomicBool::new(false),
            data: Mutex::new(PlateData {
                glowing: false,
                waxed: false,
                text_color: DyeColor::Black,
                name: None,
                controller_pos: position,
                supporting_pos: None,
                controller: false,
                controller_width: -1,
            }),
        }
    }

    fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let plate = Self::new(position);
        let mut data = plate.lock();
        data.text_color = nbt
            .get_int("TextColor")
            .and_then(|id| u8::try_from(id).ok())
            .and_then(DyeColor::by_id)
            .unwrap_or(DyeColor::Black);
        data.glowing = nbt.get_bool("Glow").unwrap_or(false);
        data.waxed = nbt.get_bool("Waxed").unwrap_or(false);
        data.name = nbt.get_string("Name").map(str::to_owned);
        if let Some(controller) = read_block_pos(nbt, "ControllerPos") {
            data.controller = false;
            data.controller_pos = controller;
        } else {
            data.controller = true;
            data.controller_pos = position;
            data.controller_width = nbt.get_int("Width").unwrap_or(0);
        }
        drop(data);
        plate
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PlateData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the client draws the plate by.
    #[must_use]
    pub fn info(&self) -> PlateInfo {
        let data = self.lock();
        PlateInfo {
            name: data.name.clone().unwrap_or_default(),
            text_color: data.text_color,
            glowing: data.glowing,
            waxed: data.waxed,
            controller_width: data.controller_width,
            controller: data.controller,
        }
    }

    /// `allowsEditing`.
    fn allows_editing(&self) -> bool {
        !self.lock().waxed
    }

    /// `sendData`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `resetData`.
    fn reset_data(&self) {
        let mut data = self.lock();
        data.controller = false;
        data.name = None;
        data.glowing = false;
        data.controller_width = -1;
    }

    /// `findController`: the controller this plate points at, or itself.
    fn find_controller(self: &Arc<Self>, world: &Arc<World>) -> Arc<Self> {
        if self.lock().controller {
            return Arc::clone(self);
        }
        let controller_pos = self.lock().controller_pos;
        if let Some(controller) = nameplate_at(world, &controller_pos) {
            controller.lock().controller = true;
            return controller;
        }
        self.lock().controller = true;
        Arc::clone(self)
    }

    fn self_arc(&self, world: &World) -> Option<Arc<Self>> {
        nameplate_at(world, &self.position)
    }

    /// `setName`: the controller's name, handed down the row.
    fn set_name(self: &Arc<Self>, world: &Arc<World>, name: Option<String>, update: bool) {
        self.lock().name = name;
        if update {
            let (block, state) = world.get_block_and_state(&self.position);
            self.update_nameplates(world, block, state.id);
            self.sync(world);
        }
    }

    /// `setTextColor`, handed down the row.
    fn set_text_color(self: &Arc<Self>, world: &Arc<World>, color: DyeColor, update: bool) {
        let mut data = self.lock();
        if !data.controller {
            return;
        }
        data.text_color = color;
        drop(data);
        if update {
            let (block, state) = world.get_block_and_state(&self.position);
            self.update_nameplates(world, block, state.id);
            self.sync(world);
        }
    }

    /// `checkAndUpdateController`: a plate with a plate of its kind on its
    /// clockwise side is no controller; one that stops being one hands its
    /// row to that plate.
    fn check_and_update_controller(self: &Arc<Self>, world: &Arc<World>) {
        let (block, state) = world.get_block_and_state(&self.position);
        let Some(facing) = facing_of(state.id) else {
            return;
        };
        let left = self.position.offset(
            facing
                .clockwise_around(pumpkin_data::block_properties::Axis::Y)
                .to_offset(),
        );
        let left_is_plate = is_same_plate(world.as_ref(), &left, block, facing);
        let was_controller = self.lock().controller;
        self.lock().controller = !left_is_plate;
        if was_controller
            && left_is_plate
            && let Some(left_plate) = nameplate_at(world, &left)
        {
            self.move_controller(world, &left_plate);
            left_plate.check_and_update_controller(world);
        }
        if self.lock().controller {
            self.lock().controller_pos = self.position;
            self.update_nameplates(world, block, state.id);
        }
        self.sync(world);
    }

    /// `updateNameplates`: the controller hands what it holds to the plates
    /// on its counter-clockwise side, and counts them.
    fn update_nameplates(&self, world: &Arc<World>, block: &Block, state: BlockStateId) {
        let Some(facing) = facing_of(state) else {
            return;
        };
        let previous = self.lock().controller_width;
        let mut width = 1;
        let mut at = self.position;
        loop {
            at = at.offset(counter_clockwise(facing).to_offset());
            if !is_same_plate(world.as_ref(), &at, block, facing) {
                break;
            }
            if let Some(plate) = nameplate_at(world, &at) {
                self.transfer_data(world, &plate);
            }
            width += 1;
        }
        self.lock().controller_width = width;
        if width != previous {
            self.sync(world);
        }
    }

    /// `transferData`.
    fn transfer_data(&self, world: &Arc<World>, plate: &Arc<Self>) {
        plate.reset_data();
        let held = {
            let data = self.lock();
            (
                data.controller_pos,
                data.name.clone(),
                data.text_color,
                data.glowing,
            )
        };
        let mut other = plate.lock();
        other.controller_pos = held.0;
        other.name = held.1;
        other.text_color = held.2;
        other.glowing = held.3;
        drop(other);
        plate.sync(world);
    }

    /// `moveController`: the controller's row goes to the plate on its left.
    fn move_controller(self: &Arc<Self>, world: &Arc<World>, other: &Arc<Self>) {
        other.lock().controller = true;
        let (glowing, name, text_color) = {
            let data = self.lock();
            (data.glowing, data.name.clone(), data.text_color)
        };
        other.lock().glowing = glowing;
        other.set_name(world, name, false);
        other.set_text_color(world, text_color, false);
        self.reset_data();
    }

    /// `hasSupport`: some plate of the row has a block behind it.
    fn has_support(self: &Arc<Self>, world: &Arc<World>) -> bool {
        if !self.lock().controller
            && let Some(controller) = nameplate_at(world, &self.lock().controller_pos)
        {
            return controller.has_support(world);
        }
        let (block, state) = world.get_block_and_state(&self.position);
        let _ = block;
        let Some(facing) = facing_of(state.id) else {
            return false;
        };
        if let Some(supporting) = self.lock().supporting_pos
            && is_same_plate(
                world.as_ref(),
                &supporting,
                Block::from_state_id(state.id),
                facing,
            )
            && has_back_support(world.as_ref(), facing, &supporting)
        {
            return true;
        }
        self.lock().supporting_pos = None;
        let mut at = self.position;
        let width = self.lock().controller_width.max(1);
        for _ in 0..width {
            if has_back_support(world.as_ref(), facing, &at) {
                self.lock().supporting_pos = Some(at);
                return true;
            }
            at = at.offset(counter_clockwise(facing).to_offset());
        }
        false
    }
}

/// The nameplate at `position`.
pub(crate) fn nameplate_at(
    world: &World,
    position: &BlockPos,
) -> Option<Arc<NameplateBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

impl BlockEntity for NameplateBlockEntity {
    /// `initialize`, then `tick`: a plate finds whether it is a controller
    /// when it first ticks; a controller that has not counted its row does.
    fn tick(&self, world: &Arc<World>) {
        let width = self.lock().controller_width;
        if self.lock().controller
            && (width == -1 || width == 0)
            && let Some(me) = self.self_arc(world)
        {
            let (block, state) = world.get_block_and_state(&self.position);
            me.update_nameplates(world, block, state.id);
        }
        if !self.initialized.swap(true, Ordering::Relaxed)
            && let Some(me) = self.self_arc(world)
        {
            me.check_and_update_controller(world);
        }
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_int("TextColor", i32::from(data.text_color.id()));
        nbt.put_bool("Glow", data.glowing);
        nbt.put_bool("Waxed", data.waxed);
        if let Some(name) = &data.name {
            nbt.put_string("Name", name.clone());
        }
        if data.controller {
            nbt.put_int("Width", data.controller_width);
        } else {
            write_block_pos(nbt, "ControllerPos", data.controller_pos);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `sendData`: the client draws the plate by what it holds.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `NameplateBlock`, in sixteen colours.
pub struct NameplateBlock;

impl BlockMetadata for NameplateBlock {
    fn ids() -> Box<[BlockId]> {
        let names: Vec<String> = crate::mods::aeronautics::envelope::COLOURS
            .iter()
            .map(|colour| format!("simulated:{colour}_nameplate"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        crate::mods::ported_blocks("simulated", &names)
    }
}

impl BlockBehaviour for NameplateBlock {
    /// `getStateForPlacement`: facing the face clicked, or the player when
    /// that is above or below; its place in a row of its colour.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = if args.direction.opposite().is_horizontal() {
            args.direction.opposite()
        } else {
            args.player
                .get_entity()
                .get_horizontal_facing()
                .opposite()
                .to_block_direction()
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                (
                    "position",
                    position_state(args.world, args.block, args.position, facing),
                ),
            ],
        )
    }

    /// `canSurvive`.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        survives(
            args.block_accessor,
            args.block,
            args.state.id,
            args.position,
        )
    }

    /// `updateShape`: the plate's place in its row follows its neighbours.
    fn placed(&self, args: PlacedArgs<'_>) {
        let next = args
            .world
            .update_from_neighbor_shapes(args.state_id, args.position);
        if next != args.state_id {
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let Some(facing) = facing_of(args.state_id) else {
            return args.state_id;
        };
        set_props(
            args.block,
            args.state_id,
            &[(
                "position",
                position_state(args.world, args.block, args.position, facing),
            )],
        )
    }

    /// `neighborChanged`: the row's controller follows its neighbours, and a
    /// row with nothing behind any of its plates goes.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let Some(plate) = nameplate_at(args.world, args.position) else {
            return;
        };
        plate.check_and_update_controller(args.world);
        if !plate.has_support(args.world) {
            args.world
                .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
        }
    }

    /// `useItemOn`: a nameplate in hand places the next of the row, a sign's
    /// dye, ink, glow ink or honeycomb styles the row, and anything else
    /// opens the screen on the client.
    fn use_with_item(&self, mut args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !args.player.get_entity().is_sneaking() && args.player.may_build() {
            let held = Block::from_registry_key(args.item_stack.item.registry_key);
            if held.is_some_and(|held| held.id == args.block.id)
                && let Some((new_pos, new_state)) = row_target(&args)
            {
                return place_in_row(&mut args, new_pos, new_state);
            }
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        // The generated data leaves the `minecraft:` off vanilla item keys.
        let key = args
            .item_stack
            .item
            .registry_key
            .trim_start_matches("minecraft:");
        // Vanilla's sign applicators: a dye or an ink sac colours the text,
        // glow ink sac lights it, honeycomb waxes it.
        let sign_item = crate::mods::aeronautics::envelope::dye_colour(args.item_stack)
            .map(SignItem::Dye)
            .or(match key {
                "ink_sac" => Some(SignItem::Dye("black")),
                "glow_ink_sac" => Some(SignItem::GlowInk),
                "honeycomb" => Some(SignItem::Honeycomb),
                _ => None,
            });
        let Some(sign_item) = sign_item else {
            return BlockActionResult::SuccessServer;
        };
        let Some(plate) = nameplate_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let controller = plate.find_controller(args.world);
        if !controller.allows_editing() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        // A sign's text as the applicator sees it: the row's colour, glow and wax.
        let (text_color, glowing, waxed) = {
            let data = controller.lock();
            (data.text_color, data.glowing, data.waxed)
        };
        let Some((text_color, glowing, waxed)) = sign_item.applied_to(text_color, glowing, waxed)
        else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let mut data = controller.lock();
        data.text_color = text_color;
        data.glowing = glowing;
        data.waxed = waxed;
        drop(data);
        let (block, state) = args.world.get_block_and_state(&controller.position);
        controller.update_nameplates(args.world, block, state.id);
        controller.sync(args.world);
        if sign_item == SignItem::Honeycomb {
            args.world.sync_world_event(
                pumpkin_data::world::WorldEvent::ParticlesWaxOn,
                *args.position,
                0,
            );
        } else {
            args.world.play_sound_fine(
                Sound::ItemDyeUse,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
        }
        BlockActionResult::SuccessServer
    }
}

/// `PlacementHelper.getOffset`: the first way along the row, nearest the
/// click, where the next plate can stand.
fn row_target(args: &UseWithItemArgs<'_>) -> Option<(BlockPos, BlockStateId)> {
    let state = args.world.get_block_state_id(args.position);
    let facing = facing_of(state)?;
    let axis = facing
        .clockwise_around(pumpkin_data::block_properties::Axis::Y)
        .to_axis();
    let single = set_props(args.block, state, &[(("position"), "single")]);
    for direction in ordered_by_distance(*args.hit.cursor_pos, |d| d.to_axis() == axis) {
        let new_pos = args.position.offset(direction.to_offset());
        if is_replaceable(args.world, new_pos)
            && survives(args.world.as_ref(), args.block, single, &new_pos)
        {
            return Some((new_pos, single));
        }
    }
    None
}

/// `placeInWorld`: the plate goes there, one of the stack.
fn place_in_row(
    args: &mut UseWithItemArgs<'_>,
    new_pos: BlockPos,
    new_state: BlockStateId,
) -> BlockActionResult {
    if !args.world.is_in_build_limit(new_pos)
        || args.world.is_in_spawn_protection(args.player, &new_pos)
    {
        return BlockActionResult::Pass;
    }
    for shape in
        pumpkin_data::BlockState::from_id(new_state).get_block_collision_shapes_at(&new_pos)
    {
        if !args
            .world
            .get_entities_at_box(&shape.at_pos(new_pos))
            .is_empty()
        {
            return BlockActionResult::Pass;
        }
    }
    // Its place in the row follows the plates beside it, as `updateShape`
    // would have it.
    let next = args.world.update_from_neighbor_shapes(new_state, &new_pos);
    args.world
        .set_block_state(&new_pos, next, BlockFlags::NOTIFY_ALL);
    args.world.play_sound_fine(
        Sound::BlockWoodPlace,
        SoundCategory::Blocks,
        &new_pos.to_centered_f64(),
        1.0,
        0.8,
    );
    if args.player.gamemode.load() != pumpkin_util::GameMode::Creative {
        args.item_stack.decrement(1);
    }
    BlockActionResult::Success
}

/// A `ByteBufCodecs.STRING_UTF8` at `at`: a `VarInt` length, then the bytes.
fn read_string(data: &[u8], at: usize) -> Option<String> {
    let mut length = 0u32;
    let mut at = at;
    for shift in [0, 7, 14] {
        let byte = *data.get(at)?;
        at += 1;
        length |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            let bytes = data.get(at..at + length as usize)?;
            return String::from_utf8(bytes.to_vec()).ok();
        }
    }
    None
}

/// `NameplateChangeNamePacket`: the controller named, then the name or none
/// as an optional string.
pub fn change_name(player: &Arc<Player>, data: &[u8]) {
    let Some(position) = read_packed_block_pos(data, 0) else {
        return;
    };
    let name = match data.get(8) {
        Some(0) => None,
        Some(_) => read_string(data, 9),
        None => return,
    };
    let world = player.world();
    if !world.level.is_chunk_loaded(&position.chunk_position())
        || !player.can_interact_with_block_at(&position, NAME_REACH_BUFFER)
    {
        return;
    }
    let Some(plate) = nameplate_at(&world, &position) else {
        return;
    };
    if !plate.allows_editing() {
        return;
    }
    plate.set_name(&world, name, true);
}

/// What vanilla's sign applicators do to a sign's text: a dye or an ink sac
/// sets its colour, glow ink sac its glow (black turns gray when it glows),
/// honeycomb its wax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignItem {
    Dye(&'static str),
    GlowInk,
    Honeycomb,
}

impl SignItem {
    /// The text's colour, glow and wax after the item is applied; `None`
    /// when it changes nothing.
    fn applied_to(
        self,
        text_color: DyeColor,
        glowing: bool,
        waxed: bool,
    ) -> Option<(DyeColor, bool, bool)> {
        match self {
            // `SignText.setColor`.
            Self::Dye(colour) => DyeColor::by_name(colour)
                .filter(|next| next.text_color() != text_color.text_color())
                .map(|next| (next, glowing, waxed)),
            // `SignText.setHasGlowingText`.
            Self::GlowInk => (!glowing).then(|| {
                let colour = if text_color.text_color() == DyeColor::Black.text_color() {
                    DyeColor::Gray
                } else {
                    text_color
                };
                (colour, true, waxed)
            }),
            Self::Honeycomb => (!waxed).then_some((text_color, glowing, true)),
        }
    }
}
