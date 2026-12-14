//! Create's table cloths (16 dyed + andesite, brass, copper covers): display
//! up to 4 decorative items or act as Stock Keeper shop stalls with price tags.
//!
//! Ported from `com.simibubi.create.content.logistics.tableCloth`
//! (`TableClothBlock`, `TableClothBlockEntity`, `TableClothFilteringBehaviour`,
//! `ShopUpdatePacket`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::filter::{self, FilteringBehaviour};
use super::inventory;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnPlaceArgs, OnShortInteractArgs,
    OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, set_props};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::packets::write_block_pos;
use crate::world::World;

/// `AllBlockEntityTypes.TABLE_CLOTH`.
pub const TABLE_CLOTH_BE: &str = "create:table_cloth";
/// S2C `AllPackets.SHOP_UPDATE`.
const SHOP_UPDATE: &str = "create:shop_update";
/// S2C `AllPackets.REMOVE_TE`.
pub(in crate::mods::create) const REMOVE_TE: &str = "create:remove_te";

/// All 19 `create:*_table_cloth` block IDs.
const TABLE_CLOTHS: [&str; 19] = [
    "create:white_table_cloth",
    "create:orange_table_cloth",
    "create:magenta_table_cloth",
    "create:light_blue_table_cloth",
    "create:yellow_table_cloth",
    "create:lime_table_cloth",
    "create:pink_table_cloth",
    "create:gray_table_cloth",
    "create:light_gray_table_cloth",
    "create:cyan_table_cloth",
    "create:purple_table_cloth",
    "create:blue_table_cloth",
    "create:brown_table_cloth",
    "create:green_table_cloth",
    "create:red_table_cloth",
    "create:black_table_cloth",
    "create:andesite_table_cloth",
    "create:brass_table_cloth",
    "create:copper_table_cloth",
];

const MAX_DISPLAY_ITEMS: usize = 4;

#[derive(Default)]
struct TableClothData {
    items: Vec<ItemStack>,
    facing_2d: i32,
    request_data: Option<NbtCompound>,
    owner: Option<Uuid>,
}

/// Create's `TableClothBlockEntity`: created when blockstate `entity=true`.
pub struct TableClothBlockEntity {
    position: BlockPos,
    data: Mutex<TableClothData>,
    price_tag: FilteringBehaviour,
}

impl TableClothBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(TableClothData::default()),
            price_tag: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let cloth = Self::new(position);
        let mut d = cloth
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = nbt.get_list("Items") {
            d.items = list
                .iter()
                .filter_map(|tag| ItemStack::read_item_stack(tag.extract_compound()?))
                .take(MAX_DISPLAY_ITEMS)
                .collect();
        }
        d.facing_2d = nbt.get_int("Facing").unwrap_or(0).clamp(0, 3);
        d.request_data = nbt.get_compound("RequestData").cloned();
        d.owner = nbt.get_uuid("OwnerUUID");
        drop(d);
        cloth.price_tag.read_nbt(nbt);
        cloth
    }

    #[must_use]
    pub fn is_shop(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .request_data
            .is_some()
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
        let mut buf = Vec::with_capacity(8);
        if write_block_pos(&mut buf, self.position).is_ok() {
            let packet = CCustomPayload::new(SHOP_UPDATE, &buf);
            world.broadcast_to_chunk(self.position.chunk_position(), &packet);
        }
    }

    fn drop_items(&self, world: &Arc<World>) {
        let items = std::mem::take(
            &mut self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .items,
        );
        let at = self.position.to_centered_f64();
        for stack in items {
            if !stack.is_empty() {
                world.drop_stack_at(at, Vector3::default(), stack);
            }
        }
    }
}

impl BlockEntity for TableClothBlockEntity {
    fn resource_location(&self) -> &'static str {
        TABLE_CLOTH_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let items: Vec<NbtTag> = d
            .items
            .iter()
            .map(|stack| {
                let mut c = NbtCompound::new();
                stack.write_item_stack(&mut c);
                NbtTag::Compound(c)
            })
            .collect();
        nbt.put("Items", NbtTag::List(items));
        nbt.put_int("Facing", d.facing_2d);
        if let Some(ref req) = d.request_data {
            nbt.put_compound("RequestData", req.clone());
        }
        if let Some(owner) = d.owner {
            nbt.put_uuid("OwnerUUID", owner);
        }
        drop(d);
        self.price_tag.write_nbt(nbt);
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

/// Broadcasts `RemoveBlockEntityPacket` (`create:remove_te`) when a block flips
/// from having a BE to not having one (table cloths, curved tracks).
pub(in crate::mods::create) fn send_remove_be(world: &World, pos: BlockPos) {
    let mut buf = Vec::with_capacity(8);
    if write_block_pos(&mut buf, pos).is_ok() {
        let packet = CCustomPayload::new(REMOVE_TE, &buf);
        world.broadcast_to_chunk(pos.chunk_position(), &packet);
    }
}

#[must_use]
pub fn table_cloth_at(world: &World, pos: &BlockPos) -> Option<Arc<TableClothBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

fn is_table_cloth_item(stack: &ItemStack) -> bool {
    stack.item.registry_key.ends_with("_table_cloth")
}

const fn horizontal_2d(dir: BlockDirection) -> i32 {
    match dir {
        BlockDirection::West => 1,
        BlockDirection::North => 2,
        BlockDirection::East => 3,
        BlockDirection::South | BlockDirection::Up | BlockDirection::Down => 0,
    }
}

/// Create's `TableClothBlock` (all 16 dyed + andesite, brass, copper covers).
pub struct TableClothBlock;

impl BlockMetadata for TableClothBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &TABLE_CLOTHS)
    }
}

impl BlockBehaviour for TableClothBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        set_props(
            args.block,
            args.block.default_state.id,
            &[("entity", bool_str(false))],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        if mods::state_prop(state, "entity") == Some("true")
            && args.world.get_block_entity(args.position).is_none()
        {
            args.world
                .add_block_entity(Arc::new(TableClothBlockEntity::new(*args.position)));
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id
            && let Some(cloth) = table_cloth_at(args.world, args.position)
        {
            cloth.drop_items(args.world);
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(cloth) = table_cloth_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if cloth.is_shop() {
            return BlockActionResult::Success;
        }
        let (popped, now_empty) = {
            let mut d = cloth
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let popped = d.items.pop();
            (popped, d.items.is_empty())
        };
        let Some(mut item) = popped else {
            return BlockActionResult::Pass;
        };
        if !args.player.inventory.insert_stack_anywhere(&mut item) && !item.is_empty() {
            args.world
                .drop_stack_at(args.position.to_centered_f64(), Vector3::default(), item);
        }
        args.world.play_sound_fine(
            Sound::EntityItemPickup,
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            0.5,
            1.2,
        );
        if now_empty {
            let state = args.world.get_block_state_id(args.position);
            let plain = set_props(args.block, state, &[("entity", "false")]);
            args.world.remove_block_entity(args.position);
            args.world
                .set_block_state(args.position, plain, BlockFlags::NOTIFY_ALL);
            send_remove_be(args.world, *args.position);
        } else {
            cloth.sync(args.world);
        }
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking()
            || args.item_stack.is_empty()
            || is_table_cloth_item(args.item_stack)
        {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let state = args.world.get_block_state_id(args.position);
        if mods::state_prop(state, "entity") != Some("true") {
            let with_be = set_props(args.block, state, &[("entity", "true")]);
            args.world
                .set_block_state(args.position, with_be, BlockFlags::NOTIFY_ALL);
            args.world
                .add_block_entity(Arc::new(TableClothBlockEntity::new(*args.position)));
        }
        let Some(cloth) = table_cloth_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        if cloth.is_shop() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        let added = {
            let mut d = cloth
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if d.items.len() >= MAX_DISPLAY_ITEMS {
                false
            } else {
                d.items.push(args.item_stack.copy_with_count(1));
                d.facing_2d = horizontal_2d(facing);
                true
            }
        };
        if !added {
            return BlockActionResult::Pass;
        }
        if args.player.gamemode.load() != GameMode::Creative {
            args.item_stack.decrement(1);
        }
        args.world.play_sound_fine(
            Sound::EntityItemFrameAddItem,
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            0.5,
            1.0,
        );
        cloth.sync(args.world);
        BlockActionResult::Success
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        let Some(cloth) = table_cloth_at(args.world, args.position) else {
            return;
        };
        if !cloth.is_shop() {
            return;
        }
        let owner = cloth
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .owner;
        if owner.is_some_and(|id| id != args.player.gameprofile.id) {
            return;
        }
        cloth
            .price_tag
            .set_value_settings(args.world, args.position, args.settings);
        cloth.sync(args.world);
        feedback_sound(args.world, args.position);
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(cloth) = table_cloth_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if !cloth.is_shop() {
            return BlockActionResult::Pass;
        }
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        if filter::is_filter_item(&held) || held.item.registry_key == "create:shopping_list" {
            return BlockActionResult::Pass;
        }
        if cloth
            .price_tag
            .on_short_interact(args.world, args.position, args.player, args.hand)
        {
            cloth.sync(args.world);
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}
