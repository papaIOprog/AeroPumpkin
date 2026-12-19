//! Simulated's linked typewriter: a block a player stands at and types on,
//! each key sending a Create redstone link network's frequency while it is
//! held down.
//!
//! A key is bound to a frequency pair, either in the typewriter's key editor
//! screen, by a linked controller held in hand, or with the typewriter item
//! in hand on a link. While a player types, the typewriter powers a
//! comparator beside it. The keys are saved with the block and with its item.
//! Ported from `S:content.blocks.redstone.linked_typewriter` (Create:
//! Aeronautics' Simulated, MIT licensed) on Create's `GhostItemMenu` and
//! `RedstoneLinkNetworkHandler`. `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use pumpkin_data::data_component_impl::BlockEntityDataImpl;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_inventory::inventory::SimpleInventory;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use uuid::Uuid;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, GetComparatorOutputArgs, OnPlaceArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{direction_name, set_props};
use crate::mods::create::logistics::redstone_requester::GhostSlot;
use crate::mods::create::redstone_link::{self, FrequencyPair};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

/// The block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:linked_typewriter";

/// `TypewriterKeyInteractionPacket` (`simulated:key_interaction`): the
/// typewriter, the key, its scancode and GLFW's action.
pub const KEY_INTERACTION: &str = "simulated:key_interaction";
/// `TypewriterDisconnectUser` (`simulated:typewriter_disconnect_user`).
pub const DISCONNECT: &str = "simulated:typewriter_disconnect_user";
/// `TypewriterKeySavePacket` (`simulated:linked_typewriter_save`).
pub const SAVE: &str = "simulated:linked_typewriter_save";
/// `TypewriterMenuModifySlots` (`simulated:entry_modify`).
pub const MODIFY_SLOTS: &str = "simulated:entry_modify";
/// `TypewriterSaveKeyToItemPacket` (`simulated:linked_typewriter_bind_item`).
pub const BIND_ITEM: &str = "simulated:linked_typewriter_bind_item";

/// `SimMenuTypes.LINKED_TYPEWRITER`.
const MENU: &str = "simulated:linked_typewriter";

/// `AllItems.LINKED_CONTROLLER`.
const LINKED_CONTROLLER: &str = "create:linked_controller";

/// `SimSoundEvents.LINKED_TYPEWRITER_DING`.
const DING: &str = "simulated:block.linked_typewriter.ding";

/// GLFW's `GLFW_PRESS`.
const GLFW_PRESS: i32 = 1;

/// `InteractionHand.MAIN_HAND`, as the packets number it.
const MAIN_HAND: i32 = 0;

/// `LinkedTypewriterBlockEntity`: the typed entry keeps this many characters.
const TYPED_ENTRY_LENGTH: usize = 25;

/// `GLFW_KEY_BACKSPACE`: the typed entry loses its last character.
const GLFW_BACKSPACE: i32 = 259;

/// `LinkedTypewriterEntries.KeyboardEntry`: a key and the link frequency
/// pressing it sends.
#[derive(Clone)]
pub struct KeyboardEntry {
    pub first: ItemStack,
    pub second: ItemStack,
    pub key: i32,
}

impl KeyboardEntry {
    fn frequency(&self) -> FrequencyPair {
        FrequencyPair::from_stacks(&self.first, &self.second)
    }

    /// `KeyboardEntry.CODEC`: `{ FirstItem, SecondItem, GLFWKey }`.
    fn read(nbt: &NbtCompound) -> Option<Self> {
        Some(Self {
            first: nbt
                .get_compound("FirstItem")
                .and_then(ItemStack::read_item_stack)
                .unwrap_or_else(|| ItemStack::EMPTY.clone()),
            second: nbt
                .get_compound("SecondItem")
                .and_then(ItemStack::read_item_stack)
                .unwrap_or_else(|| ItemStack::EMPTY.clone()),
            key: nbt.get_int("GLFWKey")?,
        })
    }

    fn write(&self, nbt: &mut NbtCompound) {
        let mut first = NbtCompound::new();
        if !self.first.is_empty() {
            self.first.write_item_stack(&mut first);
        }
        nbt.put_compound("FirstItem", first);
        let mut second = NbtCompound::new();
        if !self.second.is_empty() {
            self.second.write_item_stack(&mut second);
        }
        nbt.put_compound("SecondItem", second);
        nbt.put_int("GLFWKey", self.key);
    }

    /// `KeyboardEntry.STREAM_CODEC`: two optional stacks, then an int.
    fn read_wire(data: &mut &[u8], version: JavaVersion) -> Option<Self> {
        let first = ItemStackSerializer::read_with_version(data, &version)
            .ok()?
            .0
            .into_owned();
        let second = ItemStackSerializer::read_with_version(data, &version)
            .ok()?
            .0
            .into_owned();
        let key = data.get_i32_be().ok()?;
        Some(Self { first, second, key })
    }
}

type JavaVersion = pumpkin_util::version::JavaMinecraftVersion;

/// What the typewriter remembers.
struct TypewriterData {
    /// `LinkedTypewriterEntries`: the bound keys, in the order bound.
    keys: Vec<KeyboardEntry>,
    /// The keys held down.
    pressed: Vec<i32>,
    /// What has been typed, for the display.
    typed: String,
    /// `currentUser`: the player typing on it.
    user: Option<Uuid>,
    /// `powered`: whether a player is using it.
    powered: bool,
}

/// Which typewriter each player is using, as `PlayerTypewriterExtension`
/// keeps on the player.
fn typewriter_of_player() -> &'static Mutex<HashMap<Uuid, BlockPos>> {
    static USERS: OnceLock<Mutex<HashMap<Uuid, BlockPos>>> = OnceLock::new();
    USERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Simulated's `LinkedTypewriterBlockEntity`.
pub struct LinkedTypewriterBlockEntity {
    position: BlockPos,
    data: Mutex<TypewriterData>,
}

impl LinkedTypewriterBlockEntity {
    /// A fresh typewriter at `position`, as placing one leaves it.
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(TypewriterData {
                keys: Vec::new(),
                pressed: Vec::new(),
                typed: String::new(),
                user: None,
                powered: false,
            }),
        }
    }

    pub(in crate::mods::simulated) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let typewriter = Self::new(position);
        {
            let mut data = typewriter.lock();
            nbt.get_string("typedEntry")
                .unwrap_or("")
                .clone_into(&mut data.typed);
            if let Some(NbtTag::List(entries)) = nbt.get("Keys") {
                data.keys = entries
                    .iter()
                    .filter_map(|entry| entry.extract_compound().and_then(KeyboardEntry::read))
                    .collect();
            }
            if let Some(NbtTag::IntArray(words)) = nbt.get("CurrentUser")
                && let [a, b, c, d] = words[..]
            {
                data.user = Some(uuid_from_words(a, b, c, d));
            }
        }
        typewriter
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TypewriterData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_in_use(&self) -> bool {
        self.lock().user.is_some()
    }

    fn check_user(&self, user: Uuid) -> bool {
        self.lock().user == Some(user)
    }

    /// Whether the key on `freq` is held down here, for the link network.
    fn is_typing(&self, freq: FrequencyPair) -> bool {
        let data = self.lock();
        data.keys
            .iter()
            .any(|entry| entry.frequency() == freq && data.pressed.contains(&entry.key))
    }

    /// `checkAndStartUsing`: the player starts typing here, leaving any
    /// other typewriter they were at; whether they did.
    fn start_using(self: &Arc<Self>, world: &Arc<World>, player: &Player) -> bool {
        let id = player.gameprofile.id;
        let mut users = typewriter_of_player()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut data = self.lock();
        if data.user.is_some() {
            return false;
        }
        if let Some(previous) = users.get(&id).copied()
            && previous != self.position
            && let Some(other) = typewriter_at(world, &previous)
        {
            drop(data);
            other.disconnect_user(world, None);
            data = self.lock();
        }
        data.user = Some(id);
        data.powered = true;
        drop(data);
        users.insert(id, self.position);
        drop(users);
        // `AllSoundEvents.CONTROLLER_PUT`.
        world.play_sound_fine(
            Sound::ItemBookPut,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            1.0,
            0.95 + rand::random::<f32>() * 0.1,
        );
        send_message(player, "simulated.linked_typewriter.start_controlling");
        true
    }

    /// `disconnectUser`: the keys come up, and the player is told.
    fn disconnect_user(&self, world: &Arc<World>, player: Option<&Arc<Player>>) {
        let (pressed, user) = {
            let mut data = self.lock();
            let pressed = std::mem::take(&mut data.pressed);
            data.powered = false;
            (pressed, data.user.take())
        };
        for key in pressed {
            self.set_typing(world, key, false);
        }
        typewriter_of_player()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, at| *at != self.position);
        play_named_sound(
            world.as_ref(),
            DING,
            SoundCategory::Blocks,
            &self.position.to_centered_f64(),
            1.0,
            0.95 + rand::random::<f32>() * 0.1,
            None,
        );
        let told = player.map_or_else(
            || user.and_then(|id| world.get_player_by_uuid(id)),
            |player| Some(Arc::clone(player)),
        );
        if let Some(player) = told {
            send_message(&player, "simulated.linked_typewriter.stop_controlling");
        }
    }

    /// `LinkedTypewriterEntries.activateKey`, as `updateNetworks` then
    /// tells the link network.
    fn set_typing(&self, world: &Arc<World>, key: i32, active: bool) {
        let freq = self
            .lock()
            .keys
            .iter()
            .find(|entry| entry.key == key)
            .map(KeyboardEntry::frequency);
        if let Some(freq) = freq {
            redstone_link::set_typing(world, freq, self.position, active);
        }
    }

    /// `onKeyInteraction`: the user presses or releases `key`.
    fn on_key_interaction(
        self: &Arc<Self>,
        world: &Arc<World>,
        player: &Player,
        key: i32,
        press: bool,
    ) {
        if !self.check_user(player.gameprofile.id) {
            return;
        }
        if press {
            self.press_key(world, key);
        } else {
            self.release_key(world, key);
        }
    }

    /// `pressKey`.
    fn press_key(&self, world: &Arc<World>, key: i32) {
        let has_entry = {
            let mut data = self.lock();
            let bound = data.keys.iter().any(|entry| entry.key == key);
            if bound {
                if !data.pressed.contains(&key) {
                    data.pressed.push(key);
                }
                if key == GLFW_BACKSPACE {
                    data.typed.pop();
                } else if let Some(character) = char::from_u32(key as u32) {
                    data.typed.push(character);
                    if data.typed.len() > TYPED_ENTRY_LENGTH {
                        let cut = data.typed.len() - TYPED_ENTRY_LENGTH;
                        data.typed.drain(..cut);
                    }
                }
            }
            bound
        };
        if has_entry {
            self.set_typing(world, key, true);
            self.sync(world);
        }
    }

    /// `releaseKey`.
    fn release_key(&self, world: &Arc<World>, key: i32) {
        self.lock().pressed.retain(|pressed| *pressed != key);
        self.set_typing(world, key, false);
        self.sync(world);
    }

    /// `TypewriterKeySavePacket.handle`: the keys are replaced.
    fn set_keys(&self, world: &Arc<World>, keys: Vec<KeyboardEntry>, clear_all: bool) {
        let pressed = {
            let mut data = self.lock();
            let pressed = std::mem::take(&mut data.pressed);
            data.keys.clear();
            if !clear_all {
                data.keys = keys;
            }
            pressed
        };
        for key in pressed {
            self.set_typing(world, key, false);
        }
        self.sync(world);
    }

    /// `sendData`.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    fn tick(&self, world: &Arc<World>) {
        let (powered, user) = {
            let data = self.lock();
            (data.powered, data.user)
        };
        let state = world.get_block_state_id(&self.position);
        if let Some(next) = crate::mods::create::decoration::set_flag(
            Block::from_state_id(state),
            state,
            "powered",
            powered,
        ) && next != state
        {
            world.set_block_state(
                &self.position,
                next,
                pumpkin_world::world::BlockFlags::NOTIFY_ALL,
            );
        }
        // `playerInRange`: the user who walked off is let go.
        if let Some(id) = user {
            let in_range = world.get_player_by_uuid(id).is_some_and(|player| {
                let eye = player.get_entity().get_eye_pos();
                let centre = self.position.to_centered_f64();
                let range = player.block_interaction_range();
                eye.sub(&centre).length_squared() < range * range
            });
            if !in_range {
                self.disconnect_user(world, None);
            }
        }
    }
}

impl BlockEntity for LinkedTypewriterBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        nbt.put_string("typedEntry", data.typed.clone());
        let mut keys = Vec::new();
        for entry in &data.keys {
            let mut tag = NbtCompound::new();
            entry.write(&mut tag);
            keys.push(NbtTag::Compound(tag));
        }
        nbt.put("Keys", NbtTag::List(keys));
        if let Some(user) = data.user {
            nbt.put("CurrentUser", NbtTag::IntArray(uuid_words(user)));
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

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `destroy`: the keys come up.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disconnect_user(world, None);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `UUIDUtil.CODEC`: the UUID's four ints, most significant first.
fn uuid_words(id: Uuid) -> Vec<i32> {
    let bits = id.as_u128();
    (0..4)
        .map(|index| (bits >> (96 - 32 * index)) as i32)
        .collect()
}

fn uuid_from_words(a: i32, b: i32, c: i32, d: i32) -> Uuid {
    let bits = [a, b, c, d]
        .into_iter()
        .enumerate()
        .fold(0u128, |bits, (index, word)| {
            bits | (u128::from(word as u32) << (96 - 32 * index))
        });
    Uuid::from_u128(bits)
}

/// The player is told, on their action bar, that they started or stopped
/// typing here.
fn send_message(player: &Player, key: &'static str) {
    player.send_system_message_raw(
        &TextComponent::translate(
            key,
            [TextComponent::translate(
                "simulated.linked_typewriter.title",
                [],
            )],
        ),
        true,
    );
}

/// Whether the typewriter at `pos` has the key on `freq` held down.
pub(in crate::mods) fn typing_at(world: &World, pos: &BlockPos, freq: FrequencyPair) -> bool {
    typewriter_at(world, pos).is_some_and(|typewriter| typewriter.is_typing(freq))
}

fn typewriter_at(world: &World, position: &BlockPos) -> Option<Arc<LinkedTypewriterBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// Simulated's `LinkedTypewriterBlock`.
pub struct LinkedTypewriterBlock;

impl BlockMetadata for LinkedTypewriterBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[ENTITY])
    }
}

impl BlockBehaviour for LinkedTypewriterBlock {
    /// `getStateForPlacement`: facing the player, or away from them when
    /// they sneak.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let facing = entity
            .get_horizontal_facing()
            .to_block_direction()
            .opposite();
        let facing = if entity.is_sneaking() {
            facing.opposite()
        } else {
            facing
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing)), ("powered", "false")],
        )
    }

    /// `useItemOn`: a linked controller in hand copies its frequencies over;
    /// an empty main hand starts or stops typing, sneaking it opens the keys.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let inventory = args.player.inventory();
        if is_controller(&inventory.get_stack_in_hand(pumpkin_util::Hand::Right))
            || is_controller(&inventory.get_stack_in_hand(pumpkin_util::Hand::Left))
        {
            // The client sends the controller's frequencies itself.
            return BlockActionResult::Consume;
        }
        if args.item_stack.is_empty()
            && matches!(
                args.equipment_slot,
                pumpkin_data::data_component_impl::EquipmentSlot::MainHand(_)
            )
        {
            let Some(typewriter) = typewriter_at(args.world, args.position) else {
                return BlockActionResult::PassToDefaultBlockAction;
            };
            if args.player.get_entity().is_sneaking()
                && typewriter.start_using(args.world, args.player)
            {
                open_screen(args.player, &typewriter);
                return BlockActionResult::SuccessServer;
            }
            if typewriter.start_using(args.world, args.player) {
                return BlockActionResult::SuccessServer;
            }
            if typewriter.check_user(args.player.gameprofile.id) {
                typewriter.disconnect_user(args.world, Some(args.player));
                return BlockActionResult::SuccessServer;
            }
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    /// `getAnalogOutputSignal`: a comparator reads 15 while someone types.
    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        Some(
            u8::from(
                typewriter_at(args.world, args.position)
                    .is_some_and(|typewriter| typewriter.is_in_use()),
            ) * 15,
        )
    }
}

fn is_controller(stack: &ItemStack) -> bool {
    stack.item.registry_key == LINKED_CONTROLLER
}

/// `displayScreen`: the key editor, by `SimMenuService.openScreen` with
/// `sendToMenu`'s extra data: the typewriter, then its update tag.
fn open_screen(player: &Player, typewriter: &Arc<LinkedTypewriterBlockEntity>) {
    let Some(menu_id) = pumpkin_data::mods::menu_type_id(MENU) else {
        return;
    };
    let position = typewriter.position;
    let mut extra = position.as_long().to_be_bytes().to_vec();
    let mut nbt = NbtCompound::new();
    typewriter.write_nbt(&mut nbt);
    let bytes = pumpkin_nbt::Nbt {
        name: String::new(),
        root_tag: nbt,
    }
    .write();
    let _ = extra.put_var_int(&VarInt(bytes.len() as i32));
    extra.extend_from_slice(&bytes);
    let factory = TypewriterScreenFactory;
    let _ = player.open_modded_screen(&factory, menu_id, &extra, Some(position));
}

/// Server-side screen handler for `LinkedTypewriterMenuImpl`: the player's
/// inventory, then two fake slots the key editor shows its frequency items
/// in. Nothing moves in it.
struct TypewriterScreenHandler {
    ghosts: Arc<dyn pumpkin_inventory::inventory::Inventory>,
    behaviour: ScreenHandlerBehaviour,
}

/// `LinkedTypewriterMenuImpl.addSlots`: two ghost slots after the player's.
const GHOST_SLOTS: usize = 2;

impl ScreenHandlerFactory for TypewriterScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<Arc<Mutex<dyn ScreenHandler>>> {
        let mut handler = TypewriterScreenHandler {
            ghosts: Arc::new(SimpleInventory::new(GHOST_SLOTS)),
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
        };
        let player_inv: Arc<dyn pumpkin_inventory::inventory::Inventory> = player_inventory.clone();
        handler.add_player_slots(&player_inv);
        for slot in 0..GHOST_SLOTS {
            handler.add_slot(Arc::new(GhostSlot::new(Arc::clone(&handler.ghosts), slot)));
        }
        Some(Arc::new(Mutex::new(handler)))
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::translate("block.simulated.linked_typewriter", [])
    }
}

impl ScreenHandler for TypewriterScreenHandler {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, _slot_index: i32) -> ItemStack {
        ItemStack::EMPTY.clone()
    }
}

struct TypewriterScreenFactory;

/// `TypewriterKeyInteractionPacket.handle`.
pub(crate) fn key_interaction(player: &Arc<Player>, mut data: &[u8]) {
    let (Ok(world_position), Ok(key), Ok(_scan), Ok(action)) = (
        data.get_block_pos(&JavaVersion::V_1_21),
        data.get_i32_be(),
        data.get_i32_be(),
        data.get_i32_be(),
    ) else {
        return;
    };
    let world = player.world();
    if let Some(typewriter) = typewriter_at(&world, &world_position) {
        typewriter.on_key_interaction(&world, player, key, action == GLFW_PRESS);
    }
}

/// `TypewriterDisconnectUser.handle`.
pub(crate) fn disconnect(player: &Arc<Player>, mut data: &[u8]) {
    let Ok(position) = data.get_block_pos(&JavaVersion::V_1_21) else {
        return;
    };
    let world = player.world();
    if let Some(typewriter) = typewriter_at(&world, &position)
        && typewriter.check_user(player.gameprofile.id)
    {
        typewriter.disconnect_user(&world, Some(player));
    }
}

/// `TypewriterMenuModifySlots.handle`: the editor's own slots; the server
/// menu keeps nothing by them.
pub(crate) fn modify_slots(_player: &Arc<Player>, mut data: &[u8]) {
    for _ in 0..2 {
        if ItemStackSerializer::read_with_version(&mut data, &JavaVersion::V_1_21).is_err() {
            return;
        }
    }
}

/// `TypewriterKeySavePacket.handle`: the keys the editor saved, then the
/// typewriter and whether they are all cleared.
pub(crate) fn save(player: &Arc<Player>, mut data: &[u8]) {
    let Ok(count) = data.get_var_int() else {
        return;
    };
    let count = count.0.clamp(0, 64) as usize;
    let mut keys = Vec::with_capacity(count);
    for _ in 0..count {
        let Some(entry) = KeyboardEntry::read_wire(&mut data, JavaVersion::V_1_21) else {
            return;
        };
        keys.push(entry);
    }
    let (Ok(position), Ok(clear_all)) = (data.get_block_pos(&JavaVersion::V_1_21), data.get_bool())
    else {
        return;
    };
    let world = player.world();
    if !world.block_within_reach(player, &position, 4.0) {
        return;
    }
    if let Some(typewriter) = typewriter_at(&world, &position) {
        typewriter.set_keys(&world, keys, clear_all);
    }
}

/// `TypewriterSaveKeyToItemPacket.handle`: a key bound to the frequency of
/// the link the typewriter item was used on, saved into the item in `hand`.
pub(crate) fn bind_item(player: &Arc<Player>, mut data: &[u8]) {
    let (Ok(hand), Some(entry)) = (
        data.get_i32_be(),
        KeyboardEntry::read_wire(&mut data, JavaVersion::V_1_21),
    ) else {
        return;
    };
    let hand = if hand == MAIN_HAND {
        pumpkin_util::Hand::Right
    } else {
        pumpkin_util::Hand::Left
    };
    let inventory = player.inventory();
    let mut stack = inventory.get_stack_in_hand(hand);
    if stack.item.registry_key != "simulated:linked_typewriter" {
        return;
    }
    let mut tag = stack
        .get_data_component::<BlockEntityDataImpl>()
        .map_or_else(NbtCompound::new, |data| data.nbt.clone());
    let mut keys = match tag.get("Keys") {
        Some(NbtTag::List(keys)) => keys.clone(),
        _ => Vec::new(),
    };
    let mut saved = NbtCompound::new();
    entry.write(&mut saved);
    let replaced = keys.iter_mut().any(|key| {
        if key
            .extract_compound()
            .and_then(|key| key.get_int("GLFWKey"))
            == Some(entry.key)
        {
            *key = NbtTag::Compound(saved.clone());
            true
        } else {
            false
        }
    });
    if !replaced {
        keys.push(NbtTag::Compound(saved));
    }
    tag.put("Keys", NbtTag::List(keys));
    stack.set_data_component(BlockEntityDataImpl { nbt: tag });
    let slot = match hand {
        pumpkin_util::Hand::Right => inventory.get_selected_slot() as usize,
        pumpkin_util::Hand::Left => PlayerInventory::OFF_HAND_SLOT,
    };
    player.sync_hand_slot(slot, stack.clone());
    inventory.set_stack_in_hand(hand, stack);
}
