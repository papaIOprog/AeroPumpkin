//! Create's cart assembler and minecart anchor: assembles and disassembles
//! mounted contraptions (`create:contraption` / `OrientedContraptionEntity`)
//! onto passing minecarts.
//!
//! Ported from `com.simibubi.create.content.contraptions.mounted`
//! (`CartAssemblerBlock`, `CartAssemblerBlockEntity`, `CartAssemblerBlockItem`,
//! `CartAssembleRailType`, `MountedContraption`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::{Axis, RailShape};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::entity::ControlledContraptionEntity;
use super::gather;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetEntityCollisionShapeArgs, OnNeighborUpdateArgs, PlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::decoration::{bool_str, flag, set_props};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

/// `AllBlocks.CART_ASSEMBLER` / `AllBlockEntityTypes.CART_ASSEMBLER`.
pub const CART_ASSEMBLER: &str = "create:cart_assembler";
/// `AllBlocks.MINECART_ANCHOR`.
pub const MINECART_ANCHOR: &str = "create:minecart_anchor";

/// Cooldown ticks between cart assembler activations (`assemblyCooldown = 8`).
const ASSEMBLY_COOLDOWN: i32 = 8;
/// Max horizontal speed given to an accelerated minecart (`0.4` blocks/tick).
const ACCEL_SPEED: f64 = 0.4;

/// `CartAssemblerBlockEntity.CartMovementMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CartMovementMode {
    /// `ROTATE` (0): turns smoothly with the cart.
    #[default]
    Rotate,
    /// `ROTATE_PAUSED` (1): turns smoothly, pausing actors while rotating.
    RotatePaused,
    /// `ROTATION_LOCKED` (2): never turns with the cart.
    RotationLocked,
}

impl CartMovementMode {
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::RotatePaused,
            2 => Self::RotationLocked,
            _ => Self::Rotate,
        }
    }

    #[must_use]
    pub const fn index(self) -> i32 {
        match self {
            Self::Rotate => 0,
            Self::RotatePaused => 1,
            Self::RotationLocked => 2,
        }
    }

    #[must_use]
    pub const fn nbt_name(self) -> &'static str {
        match self {
            Self::Rotate => "ROTATE",
            Self::RotatePaused => "ROTATE_PAUSED",
            Self::RotationLocked => "ROTATION_LOCKED",
        }
    }

    #[must_use]
    pub fn from_nbt_name(name: &str) -> Self {
        match name {
            "ROTATE_PAUSED" => Self::RotatePaused,
            "ROTATION_LOCKED" => Self::RotationLocked,
            _ => Self::Rotate,
        }
    }
}

/// `CartAssemblerBlock.CartAssemblerAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CartAction {
    Assemble,
    Disassemble,
    AssembleAccelerate,
    DisassembleBrake,
    AssembleAccelerateDirectional,
    Pass,
}

impl CartAction {
    const fn should_assemble(self) -> bool {
        matches!(
            self,
            Self::Assemble | Self::AssembleAccelerate | Self::AssembleAccelerateDirectional
        )
    }

    const fn should_disassemble(self) -> bool {
        matches!(self, Self::Disassemble | Self::DisassembleBrake)
    }
}

/// Create's `CartAssemblerBlockEntity`.
pub struct CartAssemblerBlockEntity {
    position: BlockPos,
    mode: Mutex<CartMovementMode>,
    last_exception: Mutex<Option<String>>,
    cooldown: AtomicI32,
    pending: Mutex<Option<(i32, CartAction)>>,
}

impl CartAssemblerBlockEntity {
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            mode: Mutex::new(CartMovementMode::Rotate),
            last_exception: Mutex::new(None),
            cooldown: AtomicI32::new(0),
            pending: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            CartMovementMode::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
        *be.last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        be
    }

    #[must_use]
    pub fn mode(&self) -> CartMovementMode {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    fn schedule(&self, cart_id: i32, action: CartAction) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.is_none() {
            *pending = Some((cart_id, action));
        }
    }

    fn execute(&self, world: &Arc<World>, cart_id: i32, action: CartAction) {
        let Some(cart) = world.get_entity_by_id(cart_id) else {
            return;
        };
        let state = world.get_block_state_id(&self.position);
        if action.should_assemble() {
            let has_passengers = !cart
                .get_entity()
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty();
            if !has_passengers {
                self.assemble_onto(world, &cart, state);
            }
            if matches!(
                action,
                CartAction::AssembleAccelerate | CartAction::AssembleAccelerateDirectional
            ) {
                accelerate_cart(
                    world,
                    &self.position,
                    state,
                    &cart,
                    action == CartAction::AssembleAccelerateDirectional,
                );
            }
        } else if action.should_disassemble() {
            let riding = cart
                .get_entity()
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            for passenger in riding {
                if let Some(contraption) = passenger
                    .cast_any()
                    .downcast_ref::<ControlledContraptionEntity>()
                {
                    let snap_yaw = direction_yaw(horizontal_direction(state));
                    contraption.set_mounted_yaw(snap_yaw);
                    cart.get_entity()
                        .remove_passenger_sync(passenger.get_entity().entity_id);
                    contraption.disassemble(world);
                }
            }
            if action == CartAction::DisassembleBrake {
                let center = self.position.to_centered_f64();
                let diff = center - cart.get_entity().pos.load();
                cart.get_entity()
                    .velocity
                    .store(Vector3::new(diff.x / 16.0, 0.0, diff.z / 16.0));
            }
        }
    }

    fn assemble_onto(&self, world: &Arc<World>, cart: &Arc<dyn EntityBase>, state: BlockStateId) {
        let axis = rail_axis(state);
        let gathered = match gather::search_mounted(world, self.position) {
            Ok(Some(g)) => g,
            Ok(None) => return,
            Err(msg) => {
                *self
                    .last_exception
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(msg);
                self.sync(world);
                return;
            }
        };
        let initial_orientation = horizontal_direction(state);
        let mode = self.mode();
        if let Some(contraption) = ControlledContraptionEntity::assemble_mounted(
            world,
            self.position,
            axis,
            mode,
            initial_orientation,
            &gathered,
        ) {
            *self
                .last_exception
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            let contraption_base: Arc<dyn EntityBase> = contraption;
            cart.get_entity()
                .add_passenger(Arc::clone(cart), contraption_base);
            play_named_sound(
                world,
                "create:contraption_assemble",
                SoundCategory::Blocks,
                &self.position.to_centered_f64(),
                0.35,
                1.0,
                None,
            );
            self.sync(world);
        }
    }
}

impl BlockEntity for CartAssemblerBlockEntity {
    fn resource_location(&self) -> &'static str {
        CART_ASSEMBLER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let cd = self.cooldown.load(Ordering::Relaxed);
        if cd > 0 {
            self.cooldown.store(cd - 1, Ordering::Relaxed);
            return;
        }
        let next = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((cart_id, action)) = next {
            self.cooldown.store(ASSEMBLY_COOLDOWN, Ordering::Relaxed);
            self.execute(world, cart_id, action);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("ScrollValue", self.mode().index());
        super::write_assembly_exception(
            nbt,
            self.last_exception
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_deref(),
        );
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Returns the vanilla `RailShape` of a `create:cart_assembler` so
/// `MinecartEntity::tick` treats it as a straight rail.
#[must_use]
pub(crate) fn rail_shape_for_cart(block: &Block, state: BlockStateId) -> Option<RailShape> {
    if block.name != CART_ASSEMBLER {
        return None;
    }
    Some(match mods::state_prop(state, "shape") {
        Some("east_west") => RailShape::EastWest,
        _ => RailShape::NorthSouth,
    })
}

fn rail_axis(state: BlockStateId) -> Axis {
    match mods::state_prop(state, "shape") {
        Some("east_west") => Axis::X,
        _ => Axis::Z,
    }
}

/// `Direction.toYRot` for horizontal directions.
const fn direction_yaw(dir: BlockDirection) -> f32 {
    match dir {
        BlockDirection::West => 90.0,
        BlockDirection::North => 180.0,
        BlockDirection::East => 270.0,
        BlockDirection::South | BlockDirection::Up | BlockDirection::Down => 0.0,
    }
}

/// `CartAssemblerBlock.getHorizontalDirection`: facing along the rail axis
/// (flipped when `backwards == true`).
fn horizontal_direction(state: BlockStateId) -> BlockDirection {
    let backwards = flag(state, "backwards");
    match (mods::state_prop(state, "shape"), backwards) {
        (Some("east_west"), false) => BlockDirection::East,
        (Some("east_west"), true) => BlockDirection::West,
        (_, false) => BlockDirection::South,
        (_, true) => BlockDirection::North,
    }
}

/// `CartAssemblerBlock.getActionForCart`.
fn action_for_cart(state: BlockStateId, cart_has_passengers: bool) -> CartAction {
    let powered = flag(state, "powered");
    match mods::state_prop(state, "rail_type") {
        Some("regular") => {
            if powered {
                CartAction::Assemble
            } else {
                CartAction::Disassemble
            }
        }
        Some("powered_rail") => {
            if powered {
                CartAction::AssembleAccelerate
            } else {
                CartAction::DisassembleBrake
            }
        }
        Some("controller_rail") => {
            if powered {
                CartAction::AssembleAccelerateDirectional
            } else {
                CartAction::DisassembleBrake
            }
        }
        Some("detector_rail") => {
            if cart_has_passengers {
                CartAction::Disassemble
            } else {
                CartAction::AssembleAccelerate
            }
        }
        Some("activator_rail") => {
            if powered {
                CartAction::Disassemble
            } else {
                CartAction::Pass
            }
        }
        _ => CartAction::Pass,
    }
}

fn accelerate_cart(
    world: &World,
    pos: &BlockPos,
    state: BlockStateId,
    cart: &Arc<dyn EntityBase>,
    directional: bool,
) {
    let vel = cart.get_entity().velocity.load();
    let east_west = mods::state_prop(state, "shape") == Some("east_west");
    let dir = if directional {
        horizontal_direction(state)
    } else if east_west {
        let mut d = if vel.x < -1.0 / 128.0 {
            BlockDirection::West
        } else if vel.x > 1.0 / 128.0 || world.get_block_state(&pos.west()).is_solid() {
            BlockDirection::East
        } else if world.get_block_state(&pos.east()).is_solid() {
            BlockDirection::West
        } else {
            return;
        };
        if world.get_block_state(&pos.offset(d.to_offset())).is_solid() {
            d = d.opposite();
        }
        d
    } else {
        let mut d = if vel.z < -1.0 / 128.0 {
            BlockDirection::North
        } else if vel.z > 1.0 / 128.0 || world.get_block_state(&pos.north()).is_solid() {
            BlockDirection::South
        } else if world.get_block_state(&pos.south()).is_solid() {
            BlockDirection::North
        } else {
            return;
        };
        if world.get_block_state(&pos.offset(d.to_offset())).is_solid() {
            d = d.opposite();
        }
        d
    };
    let offset = dir.to_offset().to_f64() * ACCEL_SPEED;
    cart.get_entity()
        .velocity
        .store(Vector3::new(offset.x, vel.y, offset.z));
}

/// Called from `MinecartEntity::tick` whenever a minecart passes over a
/// `create:cart_assembler` block (`CartAssemblerBlock.onMinecartPass`).
pub(crate) fn on_minecart_pass(world: &Arc<World>, pos: &BlockPos, cart_id: i32) {
    let state = world.get_block_state_id(pos);
    let Some(cart) = world.get_entity_by_id(cart_id) else {
        return;
    };
    // `canAssembleTo`: rideable, furnace, or chest minecart.
    let etype = cart.get_entity().entity_type;
    if !matches!(
        etype.resource_name,
        "minecart"
            | "minecraft:minecart"
            | "furnace_minecart"
            | "minecraft:furnace_minecart"
            | "chest_minecart"
            | "minecraft:chest_minecart"
    ) {
        return;
    }
    let has_passengers = !cart
        .get_entity()
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_empty();
    let action = action_for_cart(state, has_passengers);
    if action == CartAction::Pass {
        return;
    }
    if let Some(be) = world.get_block_entity(pos)
        && let Some(assembler) = be.as_any().downcast_ref::<CartAssemblerBlockEntity>()
    {
        assembler.schedule(cart_id, action);
    }
}

fn rail_type_for_block(block: &Block) -> Option<&'static str> {
    match block.name {
        "rail" | "minecraft:rail" => Some("regular"),
        "powered_rail" | "minecraft:powered_rail" => Some("powered_rail"),
        "detector_rail" | "minecraft:detector_rail" => Some("detector_rail"),
        "activator_rail" | "minecraft:activator_rail" => Some("activator_rail"),
        "create:controller_rail" => Some("controller_rail"),
        _ => None,
    }
}

fn rail_type_for_item(item: &Item) -> Option<&'static str> {
    match item.registry_key {
        "rail" | "minecraft:rail" => Some("regular"),
        "powered_rail" | "minecraft:powered_rail" => Some("powered_rail"),
        "detector_rail" | "minecraft:detector_rail" => Some("detector_rail"),
        "activator_rail" | "minecraft:activator_rail" => Some("activator_rail"),
        "create:controller_rail" => Some("controller_rail"),
        _ => None,
    }
}

fn block_for_rail_type(rail_type: &str) -> Option<&'static Block> {
    match rail_type {
        "regular" => Some(&Block::RAIL),
        "powered_rail" => Some(&Block::POWERED_RAIL),
        "detector_rail" => Some(&Block::DETECTOR_RAIL),
        "activator_rail" => Some(&Block::ACTIVATOR_RAIL),
        "controller_rail" => Block::from_registry_key("create:controller_rail"),
        _ => None,
    }
}

fn item_for_rail_type(rail_type: &str) -> Option<&'static Item> {
    match rail_type {
        "regular" => Some(&Item::RAIL),
        "powered_rail" => Some(&Item::POWERED_RAIL),
        "detector_rail" => Some(&Item::DETECTOR_RAIL),
        "activator_rail" => Some(&Item::ACTIVATOR_RAIL),
        "controller_rail" => Item::from_registry_key("create:controller_rail"),
        _ => None,
    }
}

fn straight_shape_of(block: &Block, state: BlockStateId) -> Option<&'static str> {
    if let Some(shape) = mods::state_prop(state, "shape") {
        return matches!(shape, "east_west" | "north_south").then_some(shape);
    }
    let props = block.properties(state)?;
    for p in props.to_props() {
        if p.key_str() == "shape" {
            return match p.value_str() {
                "east_west" => Some("east_west"),
                "north_south" => Some("north_south"),
                _ => None,
            };
        }
    }
    None
}

/// Create's `CartAssemblerBlock` (`create:cart_assembler`).
pub struct CartAssemblerBlock;

impl BlockMetadata for CartAssemblerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CART_ASSEMBLER])
    }
}

impl BlockBehaviour for CartAssemblerBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(CartAssemblerBlockEntity::new(*args.position)));
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let powered = block_receives_redstone_power(args.world, args.position);
        if flag(state, "powered") != powered {
            let next = set_props(args.block, state, &[("powered", bool_str(powered))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let state = args.world.get_block_state_id(args.position);
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                // Sneak-wrench restores the embedded rail and gives the assembler item.
                let rail_type = mods::state_prop(state, "rail_type").unwrap_or("regular");
                let shape = mods::state_prop(state, "shape").unwrap_or("north_south");
                let restored = block_for_rail_type(rail_type)
                    .map_or(Block::AIR.default_state.id, |rail| {
                        set_props(rail, rail.default_state.id, &[("shape", shape)])
                    });
                args.world.remove_block_entity(args.position);
                args.world
                    .set_block_state(args.position, restored, BlockFlags::NOTIFY_ALL);
                if args.player.gamemode.load() != GameMode::Creative
                    && let Some(item) = Item::from_registry_key(CART_ASSEMBLER)
                {
                    let mut give = ItemStack::new(1, item);
                    if !args.player.inventory.insert_stack_anywhere(&mut give) && !give.is_empty() {
                        args.world.drop_stack_at(
                            args.position.to_centered_f64(),
                            Vector3::default(),
                            give,
                        );
                    }
                }
                return BlockActionResult::Success;
            }
            // Non-sneak wrench toggles `backwards` or rotates `shape`.
            let next_shape = if mods::state_prop(state, "shape") == Some("east_west") {
                "north_south"
            } else {
                "east_west"
            };
            let next = set_props(args.block, state, &[("shape", next_shape)]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            return BlockActionResult::Success;
        }
        // Right-clicking with a supported rail swaps `rail_type`.
        if let Some(new_type) = rail_type_for_item(args.item_stack.item) {
            let old_type = mods::state_prop(state, "rail_type").unwrap_or("regular");
            if new_type != old_type {
                let next = set_props(args.block, state, &[("rail_type", new_type)]);
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                if args.player.gamemode.load() != GameMode::Creative {
                    args.item_stack.decrement(1);
                    if let Some(old_item) = item_for_rail_type(old_type) {
                        let mut give = ItemStack::new(1, old_item);
                        if !args.player.inventory.insert_stack_anywhere(&mut give)
                            && !give.is_empty()
                        {
                            args.world.drop_stack_at(
                                args.position.to_centered_f64(),
                                Vector3::default(),
                                give,
                            );
                        }
                    }
                }
                return BlockActionResult::Success;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `CartAssemblerBlock.getCollisionShape`: empty for minecarts so they glide
    /// straight through the assembler block without colliding with its frame.
    fn get_entity_collision_shapes(
        &self,
        args: GetEntityCollisionShapeArgs<'_>,
    ) -> Option<Vec<BoundingBox>> {
        args.entity
            .cast_any()
            .is::<crate::entity::vehicle::minecart::MinecartEntity>()
            .then(Vec::new)
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if let Some(be) = args.world.get_block_entity(args.position)
            && let Some(assembler) = be.as_any().downcast_ref::<CartAssemblerBlockEntity>()
        {
            *assembler
                .mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                CartMovementMode::from_index(args.settings.value);
            assembler.sync(args.world);
            feedback_sound(args.world, args.position);
        }
    }
}

/// Create's `CartAssemblerBlockItem`: places a `create:cart_assembler` in-place
/// over any straight supported rail block.
pub struct CartAssemblerBlockItem;

impl ItemMetadata for CartAssemblerBlockItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[CART_ASSEMBLER])
    }
}

impl ItemBehaviour for CartAssemblerBlockItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        let Some(rail_type) = rail_type_for_block(block) else {
            return BlockActionResult::Pass;
        };
        let world = player.world();
        let state = world.get_block_state_id(&location);
        let Some(shape) = straight_shape_of(block, state) else {
            return BlockActionResult::Pass;
        };
        let Some(assembler_block) = Block::from_registry_key(CART_ASSEMBLER) else {
            return BlockActionResult::Pass;
        };
        let powered = block_receives_redstone_power(&world, &location);
        let waterlogged = mods::state_prop(state, "waterlogged") == Some("true");
        let next = set_props(
            assembler_block,
            assembler_block.default_state.id,
            &[
                ("shape", shape),
                ("rail_type", rail_type),
                ("powered", bool_str(powered)),
                ("backwards", "false"),
                ("waterlogged", bool_str(waterlogged)),
            ],
        );
        world.set_block_state(&location, next, BlockFlags::NOTIFY_ALL);
        world.add_block_entity(Arc::new(CartAssemblerBlockEntity::new(location)));
        if player.gamemode.load() != GameMode::Creative {
            item.decrement(1);
        }
        BlockActionResult::SuccessServer
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `MinecartAnchorBlock` (`create:minecart_anchor`): virtual anchor
/// inside a mounted contraption.
pub struct MinecartAnchorBlock;

impl BlockMetadata for MinecartAnchorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[MINECART_ANCHOR])
    }
}

impl BlockBehaviour for MinecartAnchorBlock {}
