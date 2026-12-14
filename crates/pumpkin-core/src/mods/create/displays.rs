//! Create's display blocks: 16 dyed Nixie tubes, Display Link (`DisplayLinkBlock`),
//! and kinetic Flap Display Board (`create:display_board`).
//!
//! Ported from `com.simibubi.create.content.redstone.nixieTube`, `displayLink`,
//! and `content.trains.display` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::data_component_impl::{CustomNameImpl, WrittenBookContentImpl};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::modded_component::{ModdedComponentCodec, register_modded_component};
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_util::version::JavaMinecraftVersion;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::decoration::{bool_str, direction_name, facing_of, flag, set_props};
use super::fluids::tank;
use super::kinetics::{self, KineticCell, KineticData, KineticEntity};
use super::logistics::inventory;
use super::observers;
use super::redstone_link;
use super::wrench;
use crate::block::blocks::redstone::get_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::entities::lectern::LecternBlockEntity;
use crate::block::entities::sign::SignBlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnScheduledTickArgs, OnStateReplacedArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::is_item;
use crate::world::World;

/// Block / BE / Component / Packet IDs.
pub const NIXIE_TUBE: &str = "create:nixie_tube";
pub const DISPLAY_LINK: &str = "create:display_link";
pub const DISPLAY_BOARD: &str = "create:display_board";
pub const FLAP_DISPLAY_BE: &str = "create:flap_display";
pub const CLICK_TO_LINK_DATA: &str = "create:click_to_link_data";
pub const CONFIGURE_DATA_GATHERER: &str = "create:configure_data_gatherer";

/// All 16 Nixie tube block IDs (`create:nixie_tube` is orange).
const NIXIE_TUBES: [(&str, &str); 16] = [
    ("orange", "create:nixie_tube"),
    ("white", "create:white_nixie_tube"),
    ("magenta", "create:magenta_nixie_tube"),
    ("light_blue", "create:light_blue_nixie_tube"),
    ("yellow", "create:yellow_nixie_tube"),
    ("lime", "create:lime_nixie_tube"),
    ("pink", "create:pink_nixie_tube"),
    ("gray", "create:gray_nixie_tube"),
    ("light_gray", "create:light_gray_nixie_tube"),
    ("cyan", "create:cyan_nixie_tube"),
    ("purple", "create:purple_nixie_tube"),
    ("blue", "create:blue_nixie_tube"),
    ("brown", "create:brown_nixie_tube"),
    ("green", "create:green_nixie_tube"),
    ("red", "create:red_nixie_tube"),
    ("black", "create:black_nixie_tube"),
];

/// `CLogistics.displayLinkRange` default (64 blocks).
const DISPLAY_LINK_RANGE: f64 = 64.0;
/// `FlapDisplayBlockEntity` minimum operating speed (`SpeedLevel.MEDIUM` = 30 RPM).
const FLAP_MIN_SPEED: f32 = 30.0;
/// Maximum display board dimensions (`32 x 32`).
const MAX_BOARD_SIZE: i32 = 32;

/// Registers the `create:click_to_link_data` modded data component codec.
pub fn register_components() {
    register_modded_component(CLICK_TO_LINK_DATA, ModdedComponentCodec::ClickToLinkData);
}

fn is_nixie_block(name: &str) -> bool {
    name == NIXIE_TUBE || name.ends_with("_nixie_tube")
}

fn dye_color_of(stack: &ItemStack) -> Option<&'static str> {
    let key = stack.item.registry_key;
    let color = key.strip_suffix("_dye")?;
    NIXIE_TUBES
        .iter()
        .find(|(c, _)| *c == color)
        .map(|(c, _)| *c)
}

fn dye_upper(color: &str) -> &'static str {
    match color {
        "orange" => "ORANGE",
        "magenta" => "MAGENTA",
        "light_blue" => "LIGHT_BLUE",
        "yellow" => "YELLOW",
        "lime" => "LIME",
        "pink" => "PINK",
        "gray" => "GRAY",
        "light_gray" => "LIGHT_GRAY",
        "cyan" => "CYAN",
        "purple" => "PURPLE",
        "blue" => "BLUE",
        "brown" => "BROWN",
        "green" => "GREEN",
        "red" => "RED",
        "black" => "BLACK",
        _ => "WHITE",
    }
}

fn json_literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 16);
    escaped.push_str("{\"text\":\"");
    for ch in text.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => {}
            c => escaped.push(c),
        }
    }
    escaped.push_str("\"}");
    escaped
}

fn plain_text_from_json(json: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(json) {
        if let Some(s) = val.as_str() {
            return s.to_owned();
        }
        if let Some(s) = val.get("text").and_then(serde_json::Value::as_str) {
            return s.to_owned();
        }
    }
    json.to_owned()
}

fn name_tag_or_clipboard_text(stack: &ItemStack) -> Option<String> {
    if stack.item.id == Item::NAME_TAG.id
        && let Some(custom) = stack.get_data_component::<CustomNameImpl>()
    {
        return Some(custom.name.clone().get_text());
    }
    if is_item(stack, "create:clipboard")
        && let Some(cid) = mods::data_component_type_id("create:clipboard_content")
        && let Some(NbtTag::Compound(content)) = stack.get_modded_component(cid)
        && let Some(pages) = content.get_list("pages")
    {
        let idx = content
            .get_int("previously_opened_page")
            .unwrap_or(0)
            .max(0) as usize;
        let page = pages.get(idx).or_else(|| pages.first());
        if let Some(NbtTag::List(entries)) = page {
            let mut lines = Vec::new();
            for entry in entries {
                if let Some(c) = entry.extract_compound()
                    && let Some(text_tag) = c.get("text")
                {
                    let s = match text_tag {
                        NbtTag::String(s) => plain_text_from_json(s),
                        NbtTag::Compound(tc) => tc.get_string("text").unwrap_or("").to_owned(),
                        _ => String::new(),
                    };
                    if !s.is_empty() {
                        lines.push(s);
                    }
                }
            }
            if !lines.is_empty() {
                return Some(lines.join("\n"));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 1. Nixie Tubes (16 dyed blocks, shared BE `create:nixie_tube`)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NixieData {
    redstone_strength: i32,
    custom_text_index: i32,
    raw_custom_text: Option<String>,
    custom_text: Option<String>,
}

/// Create's `NixieTubeBlockEntity` (`create:nixie_tube`).
pub struct NixieTubeBlockEntity {
    position: BlockPos,
    data: Mutex<NixieData>,
}

impl NixieTubeBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(NixieData::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(raw) = nbt.get_string("RawCustomText") {
            d.raw_custom_text = Some(raw.to_owned());
            d.custom_text = Some(nbt.get_string("CustomText").unwrap_or(raw).to_owned());
            d.custom_text_index = nbt.get_int("CustomTextIndex").unwrap_or(0).max(0);
        } else {
            d.redstone_strength = nbt.get_int("RedstoneStrength").unwrap_or(0).clamp(0, 15);
        }
        drop(d);
        be
    }

    #[must_use]
    pub fn reacts_to_redstone(&self) -> bool {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .custom_text
            .is_none()
    }

    pub fn update_redstone_strength(&self, world: &Arc<World>, strength: i32) {
        let clamped = strength.clamp(0, 15);
        let changed = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if d.custom_text.is_some() || d.redstone_strength == clamped {
                false
            } else {
                d.redstone_strength = clamped;
                true
            }
        };
        if changed {
            self.sync(world);
        }
    }

    pub fn display_custom_text(&self, world: &Arc<World>, json: &str, index: i32) {
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.raw_custom_text = Some(json.to_owned());
        d.custom_text = Some(json.to_owned());
        d.custom_text_index = index;
        drop(d);
        self.sync(world);
    }

    pub fn clear_custom_text(&self, world: &Arc<World>) {
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.raw_custom_text = None;
        d.custom_text = None;
        d.custom_text_index = 0;
        drop(d);
        self.sync(world);
    }

    /// Plain text currently displayed by this nixie tube (for `DisplaySource` `create:nixie_tube`).
    #[must_use]
    pub fn displayed_string(&self) -> String {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.custom_text.as_ref().map_or_else(
            || format!("{:02}", d.redstone_strength),
            |json| plain_text_from_json(json),
        )
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl BlockEntity for NixieTubeBlockEntity {
    fn resource_location(&self) -> &'static str {
        NIXIE_TUBE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref custom) = d.custom_text {
            nbt.put_int("CustomTextIndex", d.custom_text_index);
            nbt.put_string(
                "RawCustomText",
                d.raw_custom_text.as_deref().unwrap_or(custom).to_owned(),
            );
            nbt.put_string("CustomText", custom.clone());
        } else {
            nbt.put_int("RedstoneStrength", d.redstone_strength);
        }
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

#[must_use]
pub fn nixie_at(world: &World, pos: &BlockPos) -> Option<Arc<NixieTubeBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

fn nixie_row_left(state: BlockStateId) -> BlockDirection {
    let facing = facing_of(state).unwrap_or(BlockDirection::North);
    match mods::state_prop(state, "double_face") {
        Some("wall") => BlockDirection::Up,
        Some("wall_reversed") => BlockDirection::Down,
        _ => facing.opposite(),
    }
}

fn same_nixie_orientation(a: BlockStateId, b: BlockStateId) -> bool {
    is_nixie_block(Block::from_state_id(b).name)
        && mods::state_prop(a, "facing") == mods::state_prop(b, "facing")
        && mods::state_prop(a, "double_face") == mods::state_prop(b, "double_face")
        && mods::state_prop(a, "waterlogged") == mods::state_prop(b, "waterlogged")
}

/// Walks a contiguous row of same-orientation nixie tubes left-to-right.
#[must_use]
pub fn walk_nixies(world: &World, pos: BlockPos) -> Vec<BlockPos> {
    let state = world.get_block_state_id(&pos);
    if !is_nixie_block(Block::from_state_id(state).name) {
        return Vec::new();
    }
    let left = nixie_row_left(state);
    let right = left.opposite();
    let mut start = pos;
    for _ in 0..64 {
        let next = start.offset(left.to_offset());
        if same_nixie_orientation(state, world.get_block_state_id(&next)) {
            start = next;
        } else {
            break;
        }
    }
    let mut row = vec![start];
    let mut cur = start;
    for _ in 0..64 {
        let next = cur.offset(right.to_offset());
        if same_nixie_orientation(state, world.get_block_state_id(&next)) {
            row.push(next);
            cur = next;
        } else {
            break;
        }
    }
    row
}

fn nixie_connected_dir(state: BlockStateId) -> BlockDirection {
    let facing = facing_of(state).unwrap_or(BlockDirection::North);
    match mods::state_prop(state, "double_face") {
        Some("ceiling") => BlockDirection::Down,
        Some("floor") => BlockDirection::Up,
        _ => facing,
    }
}

/// Create's `NixieTubeBlock` (all 16 dye colors).
pub struct NixieTubeBlock;

impl BlockMetadata for NixieTubeBlock {
    fn ids() -> Box<[BlockId]> {
        let names: [&str; 16] = std::array::from_fn(|i| NIXIE_TUBES[i].1);
        crate::mods::ported_blocks("create", &names)
    }
}

impl BlockBehaviour for NixieTubeBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked = args.direction.opposite();
        let horiz = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let (double_face, facing) = match clicked {
            BlockDirection::Up => ("floor", horiz.rotate_clockwise()),
            BlockDirection::Down => ("ceiling", horiz.rotate_clockwise()),
            wall => ("wall", wall),
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("double_face", double_face),
                ("facing", direction_name(facing)),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(NixieTubeBlockEntity::new(*args.position)));
        }
        let state = args.world.get_block_state_id(args.position);
        let p = redstone_link::redstone_link_power(
            args.world,
            args.position,
            nixie_connected_dir(state),
        );
        if let Some(nixie) = nixie_at(args.world, args.position) {
            nixie.update_redstone_strength(args.world, i32::from(p));
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let Some(nixie) = nixie_at(args.world, args.position) else {
            return;
        };
        if !nixie.reacts_to_redstone() {
            return;
        }
        let state = args.world.get_block_state_id(args.position);
        let p = redstone_link::redstone_link_power(
            args.world,
            args.position,
            nixie_connected_dir(state),
        );
        nixie.update_redstone_strength(args.world, i32::from(p));
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(nixie) = nixie_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        if !nixie.reacts_to_redstone() {
            nixie.clear_custom_text(args.world);
            let state = args.world.get_block_state_id(args.position);
            let p = redstone_link::redstone_link_power(
                args.world,
                args.position,
                nixie_connected_dir(state),
            );
            nixie.update_redstone_strength(args.world, i32::from(p));
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if let Some(text) = name_tag_or_clipboard_text(args.item_stack) {
            let first_line = text.lines().next().unwrap_or(&text);
            let json = json_literal(first_line);
            for (i, p) in walk_nixies(args.world, *args.position)
                .into_iter()
                .enumerate()
            {
                if let Some(nixie) = nixie_at(args.world, &p) {
                    nixie.display_custom_text(args.world, &json, i as i32);
                }
            }
            return BlockActionResult::Success;
        }
        if let Some(color) = dye_color_of(args.item_stack)
            && let Some((_, target_name)) = NIXIE_TUBES.iter().find(|(c, _)| *c == color)
            && let Some(target_block) = Block::from_registry_key(target_name)
        {
            for p in walk_nixies(args.world, *args.position) {
                let st = args.world.get_block_state_id(&p);
                let next = set_props(
                    target_block,
                    target_block.default_state.id,
                    &[
                        (
                            "double_face",
                            mods::state_prop(st, "double_face").unwrap_or("floor"),
                        ),
                        ("facing", mods::state_prop(st, "facing").unwrap_or("north")),
                        (
                            "waterlogged",
                            mods::state_prop(st, "waterlogged").unwrap_or("false"),
                        ),
                    ],
                );
                let prev_be = args.world.get_block_entity(&p);
                args.world.set_block_state(&p, next, BlockFlags::NOTIFY_ALL);
                if let Some(be) = prev_be {
                    args.world.add_block_entity(be);
                }
            }
            args.world.play_sound_fine(
                Sound::ItemDyeUse,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// 2. Display Board (`create:display_board`, BE `create:flap_display`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FlapSection {
    width: f32,
    cycle: String,
    text: String,
    right_aligned: bool,
    single_flap: bool,
    gap: bool,
    wide: bool,
}

#[derive(Debug, Clone)]
struct FlapLine {
    key: String,
    sections: Vec<FlapSection>,
    manual: bool,
    glowing: bool,
    dye: Option<String>,
}

impl FlapLine {
    fn default_for_width(x_size: i32) -> Self {
        let width = (x_size.max(1) as f32) * 16.0 - 2.0;
        Self {
            key: "Default".to_owned(),
            sections: vec![FlapSection {
                width,
                cycle: "alphabet".to_owned(),
                text: String::new(),
                right_aligned: false,
                single_flap: false,
                gap: false,
                wide: false,
            }],
            manual: false,
            glowing: false,
            dye: None,
        }
    }

    fn write_layout_nbt(&self) -> NbtCompound {
        let mut c = NbtCompound::new();
        c.put_string("Key", self.key.clone());
        let secs: Vec<NbtTag> = self
            .sections
            .iter()
            .map(|s| {
                let mut sc = NbtCompound::new();
                sc.put_float("Width", s.width);
                sc.put_string("Cycle", s.cycle.clone());
                if s.right_aligned {
                    sc.put_bool("RightAligned", true);
                }
                if s.single_flap {
                    sc.put_bool("SingleFlap", true);
                }
                if s.gap {
                    sc.put_bool("Gap", true);
                }
                if s.wide {
                    sc.put_bool("Wide", true);
                }
                if !s.text.is_empty() {
                    sc.put_string("Text", json_literal(&s.text));
                }
                NbtTag::Compound(sc)
            })
            .collect();
        c.put("Sections", NbtTag::List(secs));
        c
    }

    fn read_layout_nbt(c: &NbtCompound, x_size: i32) -> Self {
        let mut line = Self::default_for_width(x_size);
        if let Some(k) = c.get_string("Key") {
            k.clone_into(&mut line.key);
        }
        if let Some(list) = c.get_list("Sections") {
            let mut secs = Vec::new();
            for tag in list {
                if let Some(sc) = tag.extract_compound() {
                    secs.push(FlapSection {
                        width: sc.get_float("Width").unwrap_or(14.0),
                        cycle: sc.get_string("Cycle").unwrap_or("alphabet").to_owned(),
                        text: sc
                            .get_string("Text")
                            .map(plain_text_from_json)
                            .unwrap_or_default(),
                        right_aligned: sc.get_bool("RightAligned").unwrap_or(false),
                        single_flap: sc.get_bool("SingleFlap").unwrap_or(false),
                        gap: sc.get_bool("Gap").unwrap_or(false),
                        wide: sc.get_bool("Wide").unwrap_or(false),
                    });
                }
            }
            if !secs.is_empty() {
                line.sections = secs;
            }
        }
        line
    }
}

struct FlapDisplayState {
    is_controller: bool,
    x_size: i32,
    y_size: i32,
    lines: Vec<FlapLine>,
    lazy_tick: i32,
}

impl Default for FlapDisplayState {
    fn default() -> Self {
        Self {
            is_controller: true,
            x_size: 1,
            y_size: 1,
            lines: vec![
                FlapLine::default_for_width(1),
                FlapLine::default_for_width(1),
            ],
            lazy_tick: 0,
        }
    }
}

/// Create's `FlapDisplayBlockEntity` (`create:flap_display`).
pub struct FlapDisplayBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<FlapDisplayState>,
}

impl FlapDisplayBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            state: Mutex::new(FlapDisplayState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        *be.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.is_controller = nbt.get_bool("Controller").unwrap_or(false);
        s.x_size = nbt.get_int("XSize").unwrap_or(1).clamp(1, MAX_BOARD_SIZE);
        s.y_size = nbt.get_int("YSize").unwrap_or(1).clamp(1, MAX_BOARD_SIZE);
        let num_lines = (s.y_size * 2) as usize;
        s.lines = (0..num_lines)
            .map(|j| {
                let mut line = nbt.get_compound(&format!("Display{j}")).map_or_else(
                    || FlapLine::default_for_width(s.x_size),
                    |c| FlapLine::read_layout_nbt(c, s.x_size),
                );
                line.manual = nbt.get_bool(&format!("CustomLine{j}")).unwrap_or(false);
                line.glowing = nbt.get_bool(&format!("GlowingLine{j}")).unwrap_or(false);
                line.dye = nbt.get_string(&format!("Dye{j}")).map(str::to_owned);
                line
            })
            .collect();
        drop(s);
        be
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.lock_kinetic().effective_speed().abs() >= FLAP_MIN_SPEED
    }

    #[must_use]
    pub fn max_rows(&self) -> usize {
        (self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .y_size
            .max(1)
            * 2) as usize
    }

    #[must_use]
    pub fn max_char_count(&self) -> usize {
        let x = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .x_size
            .max(1) as f32;
        ((x * 16.0 - 2.0) / 3.5).floor().max(1.0) as usize
    }

    /// Walks up and left to locate this board multiblock's controller.
    #[must_use]
    pub fn find_controller(&self, world: &World) -> Option<Arc<Self>> {
        let state = world.get_block_state_id(&self.position);
        let facing = facing_of(state)?;
        let left = facing.rotate_clockwise();
        let mut cursor = self.position;
        for _ in 0..MAX_BOARD_SIZE {
            let up = cursor.up();
            let (ub, us) = world.get_block_and_state(&up);
            if ub.name == DISPLAY_BOARD && facing_of(us.id) == Some(facing) && flag(us.id, "down") {
                cursor = up;
            } else {
                break;
            }
        }
        for _ in 0..MAX_BOARD_SIZE {
            let l = cursor.offset(left.to_offset());
            let (lb, ls) = world.get_block_and_state(&l);
            if lb.name == DISPLAY_BOARD && facing_of(ls.id) == Some(facing) && !flag(ls.id, "up") {
                cursor = l;
            } else {
                break;
            }
        }
        flap_display_at(world, &cursor)
    }

    /// Recomputes `Controller`, `XSize`, `YSize` and resizes line buffers.
    pub fn update_controller_status(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = facing_of(state) else {
            return;
        };
        let left = facing.rotate_clockwise();
        let right = left.opposite();
        let left_pos = self.position.offset(left.to_offset());
        let is_ctrl = !flag(state, "up")
            && (world.get_block(&left_pos).name != DISPLAY_BOARD
                || world.get_block_state_id(&left_pos) != state);

        let (x_size, y_size) = if is_ctrl {
            let mut x = 1;
            let mut cur = self.position;
            while x < MAX_BOARD_SIZE {
                let next = cur.offset(right.to_offset());
                if world.get_block(&next).name == DISPLAY_BOARD
                    && facing_of(world.get_block_state_id(&next)) == Some(facing)
                {
                    x += 1;
                    cur = next;
                } else {
                    break;
                }
            }
            let mut y = 1;
            let mut cur = self.position;
            while y < MAX_BOARD_SIZE && flag(world.get_block_state_id(&cur), "down") {
                let below = cur.down();
                if world.get_block(&below).name == DISPLAY_BOARD
                    && facing_of(world.get_block_state_id(&below)) == Some(facing)
                {
                    y += 1;
                    cur = below;
                } else {
                    break;
                }
            }
            (x, y)
        } else {
            (1, 1)
        };

        let changed = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.is_controller == is_ctrl && s.x_size == x_size && s.y_size == y_size {
                false
            } else {
                s.is_controller = is_ctrl;
                s.x_size = x_size;
                s.y_size = y_size;
                let wanted = (y_size * 2) as usize;
                let width = (x_size as f32) * 16.0 - 2.0;
                s.lines
                    .resize_with(wanted, || FlapLine::default_for_width(x_size));
                for line in &mut s.lines {
                    if let Some(first) = line.sections.first_mut() {
                        first.width = width;
                    }
                }
                true
            }
        };
        if changed {
            self.sync(world);
        }
    }

    /// Writes `text` onto `line_index` (respecting `manual` lines when `from_link == true`).
    pub fn apply_text_line(
        &self,
        world: &Arc<World>,
        line_index: usize,
        text: &str,
        from_link: bool,
    ) -> bool {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let width = (s.x_size.max(1) as f32) * 16.0 - 2.0;
        let Some(line) = s.lines.get_mut(line_index) else {
            return false;
        };
        if from_link && line.manual {
            return false;
        }
        if line.sections.is_empty() {
            line.sections.push(FlapSection {
                width,
                cycle: "alphabet".to_owned(),
                text: text.to_owned(),
                right_aligned: false,
                single_flap: false,
                gap: false,
                wide: false,
            });
        } else {
            line.sections[0].width = width;
            text.clone_into(&mut line.sections[0].text);
        }
        if !from_link {
            line.manual = !text.is_empty();
        }
        drop(s);
        self.sync(world);
        true
    }

    fn set_line_glowing(&self, world: &Arc<World>, line_index: usize) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(line) = s.lines.get_mut(line_index) {
            line.glowing = true;
            drop(s);
            self.sync(world);
        }
    }

    fn set_line_dye(&self, world: &Arc<World>, line_index: usize, color: &str) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(line) = s.lines.get_mut(line_index) {
            line.dye = (color != "white").then(|| dye_upper(color).to_owned());
            drop(s);
            self.sync(world);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

impl KineticEntity for FlapDisplayBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
}

impl BlockEntity for FlapDisplayBlockEntity {
    fn resource_location(&self) -> &'static str {
        FLAP_DISPLAY_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let should_check = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.lazy_tick += 1;
            if s.lazy_tick >= 10 {
                s.lazy_tick = 0;
                true
            } else {
                false
            }
        };
        if should_check {
            self.update_controller_status(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = *self.lock_kinetic();
        kinetics::write_nbt(&data, nbt);
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Controller", s.is_controller);
        nbt.put_int("XSize", s.x_size);
        nbt.put_int("YSize", s.y_size);
        for (j, line) in s.lines.iter().enumerate() {
            if line.manual {
                nbt.put_bool(&format!("CustomLine{j}"), true);
            }
            if line.glowing {
                nbt.put_bool(&format!("GlowingLine{j}"), true);
            }
            if let Some(ref dye) = line.dye {
                nbt.put_string(&format!("Dye{j}"), dye.clone());
            }
            nbt.put_compound(&format!("Display{j}"), line.write_layout_nbt());
        }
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

#[must_use]
pub fn flap_display_at(world: &World, pos: &BlockPos) -> Option<Arc<FlapDisplayBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// Updates `up`/`down` vertical connections across the horizontal row containing `pos`.
fn update_board_row(world: &Arc<World>, pos: BlockPos) {
    let (block, state) = world.get_block_and_state(&pos);
    if block.name != DISPLAY_BOARD {
        return;
    }
    let Some(facing) = facing_of(state.id) else {
        return;
    };
    let left = facing.rotate_clockwise();
    let right = left.opposite();
    let mut row = vec![pos];
    for dir in [left, right] {
        let mut cur = pos;
        for _ in 0..MAX_BOARD_SIZE {
            let next = cur.offset(dir.to_offset());
            if world.get_block(&next).name == DISPLAY_BOARD
                && facing_of(world.get_block_state_id(&next)) == Some(facing)
            {
                row.push(next);
                cur = next;
            } else {
                break;
            }
        }
    }
    let all_up = row.iter().all(|p| {
        let u = p.up();
        world.get_block(&u).name == DISPLAY_BOARD
            && facing_of(world.get_block_state_id(&u)) == Some(facing)
    });
    let all_down = row.iter().all(|p| {
        let d = p.down();
        world.get_block(&d).name == DISPLAY_BOARD
            && facing_of(world.get_block_state_id(&d)) == Some(facing)
    });
    for p in row {
        let st = world.get_block_state_id(&p);
        let next = set_props(
            block,
            st,
            &[("up", bool_str(all_up)), ("down", bool_str(all_down))],
        );
        if next != st {
            kinetics::switch_to_block_state(world, &p, next);
        }
        if let Some(be) = flap_display_at(world, &p) {
            be.update_controller_status(world);
        }
    }
}

/// Create's `FlapDisplayBlock` (`create:display_board`).
pub struct FlapDisplayBlock;

impl BlockMetadata for FlapDisplayBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[DISPLAY_BOARD])
    }
}

impl BlockBehaviour for FlapDisplayBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .opposite()
            .to_block_direction();
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("facing", direction_name(facing)),
                ("up", "false"),
                ("down", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FlapDisplayBlockEntity::new(*args.position)));
        }
        kinetics::reset(args.world, args.position);
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        update_board_row(args.world, *args.position);
        update_board_row(args.world, args.position.up());
        update_board_row(args.world, args.position.down());
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            if let Some(be) = args.world.get_block_entity(args.position) {
                kinetics::removed(args.world, &be);
            }
            update_board_row(args.world, args.position.up());
            update_board_row(args.world, args.position.down());
            if let Some(facing) = facing_of(args.old_state_id) {
                let left = facing.rotate_clockwise();
                update_board_row(args.world, args.position.offset(left.to_offset()));
                update_board_row(
                    args.world,
                    args.position.offset(left.opposite().to_offset()),
                );
            }
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(be) = flap_display_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let Some(ctrl) = be.find_controller(args.world) else {
            return BlockActionResult::Pass;
        };
        if !ctrl.is_running() {
            return BlockActionResult::Pass;
        }
        let hit_y = f64::from(args.position.0.y) + f64::from(args.hit.cursor_pos.y);
        let line = ((2.0 * (f64::from(ctrl.position.0.y) - hit_y + 1.0)).floor() as isize)
            .clamp(0, ctrl.max_rows().saturating_sub(1) as isize) as usize;
        ctrl.apply_text_line(args.world, line, "", false);
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let Some(be) = flap_display_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let Some(ctrl) = be.find_controller(args.world) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        let hit_y = f64::from(args.position.0.y) + f64::from(args.hit.cursor_pos.y);
        let line = ((2.0 * (f64::from(ctrl.position.0.y) - hit_y + 1.0)).floor() as isize)
            .clamp(0, ctrl.max_rows().saturating_sub(1) as isize) as usize;

        if args.item_stack.item.id == Item::GLOW_INK_SAC.id {
            ctrl.set_line_glowing(args.world, line);
            args.world.play_sound_fine(
                Sound::ItemGlowInkSacUse,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            return BlockActionResult::Success;
        }
        if let Some(color) = dye_color_of(args.item_stack) {
            ctrl.set_line_dye(args.world, line, color);
            args.world.play_sound_fine(
                Sound::ItemDyeUse,
                SoundCategory::Blocks,
                &args.position.to_centered_f64(),
                1.0,
                1.0,
            );
            return BlockActionResult::Success;
        }
        if let Some(text) = name_tag_or_clipboard_text(args.item_stack) {
            if !ctrl.is_running() {
                return BlockActionResult::PassToDefaultBlockAction;
            }
            for (offset, piece) in text.lines().enumerate() {
                ctrl.apply_text_line(args.world, line + offset, piece, false);
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

// ---------------------------------------------------------------------------
// 3. Display Link (`create:display_link`) & Display Sources / Targets
// ---------------------------------------------------------------------------

struct DisplayLinkData {
    target_offset: BlockPos,
    target_line: i32,
    source_id: Option<String>,
    source_config: NbtCompound,
    refresh_ticks: i32,
}

impl Default for DisplayLinkData {
    fn default() -> Self {
        Self {
            target_offset: BlockPos::new(0, 0, 0),
            target_line: 0,
            source_id: None,
            source_config: NbtCompound::new(),
            refresh_ticks: 0,
        }
    }
}

/// Create's `DisplayLinkBlockEntity` (`create:display_link`).
pub struct DisplayLinkBlockEntity {
    position: BlockPos,
    data: Mutex<DisplayLinkData>,
    pulse: AtomicBool,
}

impl DisplayLinkBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(DisplayLinkData::default()),
            pulse: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut d = be
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.target_offset = inventory::read_block_pos(nbt, "TargetOffset")
            .unwrap_or_else(|| BlockPos::new(0, 0, 0));
        d.target_line = nbt.get_int("TargetLine").unwrap_or(0).max(0);
        if let Some(src) = nbt.get_compound("Source") {
            d.source_id = src.get_string("Id").map(str::to_owned);
            d.source_config = src.clone();
        }
        drop(d);
        be
    }

    #[must_use]
    pub fn target_pos(&self) -> BlockPos {
        let off = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target_offset;
        BlockPos(self.position.0 + off.0)
    }

    pub fn set_target_offset(&self, world: &Arc<World>, offset: BlockPos) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target_offset = offset;
        self.sync(world);
    }

    fn source_pos(&self, world: &World) -> BlockPos {
        let facing =
            facing_of(world.get_block_state_id(&self.position)).unwrap_or(BlockDirection::North);
        self.position.offset(facing.opposite().to_offset())
    }

    /// Applies `DisplayLinkConfigurationPacket` (`create:configure_data_gatherer`).
    pub fn configure(&self, world: &Arc<World>, config: NbtCompound, target_line: i32) {
        {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            d.target_line = target_line.max(0);
            if let Some(id) = config.get_string("Id") {
                if d.source_id.as_deref() == Some(id) {
                    for (k, v) in config.child_tags {
                        d.source_config.put(&k, v);
                    }
                } else {
                    d.source_id = Some(id.to_owned());
                    d.source_config = config;
                }
            }
        }
        self.update_gathered_data(world);
    }

    /// Evaluates the configured source and pushes formatted lines into the target.
    pub fn update_gathered_data(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        if flag(state, "powered") {
            return;
        }
        let src_pos = self.source_pos(world);
        let (target_offset, target_line, source_id, source_config) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if d.source_id.is_none() {
                d.source_id = default_source_for_block(world, &src_pos).map(str::to_owned);
            }
            (
                d.target_offset,
                d.target_line.max(0) as usize,
                d.source_id.clone(),
                d.source_config.clone(),
            )
        };
        if target_offset == BlockPos::new(0, 0, 0) {
            return;
        }
        let Some(ref sid) = source_id else {
            return;
        };
        let target_pos = BlockPos(self.position.0 + target_offset.0);
        let lines = evaluate_display_source(world, &src_pos, sid, &source_config);
        if write_to_display_target(world, &target_pos, target_line, &lines) {
            self.pulse.store(true, Ordering::Relaxed);
            self.sync(world);
        }
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }
}

fn default_source_for_block(world: &World, pos: &BlockPos) -> Option<&'static str> {
    let block = world.get_block(pos);
    match block.name {
        "create:speedometer" => Some("create:kinetic_speed"),
        "create:stressometer" => Some("create:kinetic_stress"),
        "create:cuckoo_clock" | "create:mysterious_cuckoo_clock" => Some("create:time_of_day"),
        "create:fluid_tank" | "create:creative_fluid_tank" => Some("create:boiler"),
        "create:stockpile_switch" => Some("create:fill_level"),
        "create:content_observer" => Some("create:count_items"),
        "create:elevator_contact" => Some("create:current_floor"),
        "create:belt" | "create:depot" | "create:weighted_ejector" => Some("create:item_names"),
        "create:andesite_tunnel" | "create:brass_tunnel" => Some("create:accumulate_items"),
        "create:factory_gauge" => Some("create:gauge_status"),
        "create:track_station" => Some("create:train_status"),
        "create:track_observer" => Some("create:observed_train_name"),
        name if is_nixie_block(name) => Some("create:nixie_tube"),
        name if name.ends_with("_seat") => Some("create:entity_name"),
        _ if block.id == Block::TARGET.id => Some("create:redstone_power"),
        _ if block.id == Block::ENCHANTING_TABLE.id => Some("create:enchant_power"),
        _ => None,
    }
}

#[expect(clippy::too_many_lines)]
fn evaluate_display_source(
    world: &Arc<World>,
    src_pos: &BlockPos,
    source_id: &str,
    config: &NbtCompound,
) -> Vec<String> {
    let label = config.get_string("Label").unwrap_or("").trim();
    let with_label = |val: String| -> String {
        if label.is_empty() {
            val
        } else {
            format!("{label} {val}")
        }
    };

    let canonical = source_id.strip_prefix("create:").unwrap_or(source_id);
    match canonical {
        "kinetic_speed" | "speedometer_source_kinetic_speed" => {
            let speed = kinetics::data_at(world, src_pos).map_or(0.0, |d| d.speed);
            let dir = config.get_int("Directional").unwrap_or(0);
            let shown = if dir != 0 { speed } else { speed.abs() };
            vec![with_label(format!("{shown:.0} RPM"))]
        }
        "kinetic_stress" | "stressometer_source_kinetic_stress" => {
            let (stress, cap) =
                kinetics::data_at(world, src_pos).map_or((0.0, 0.0), |d| (d.stress, d.capacity));
            let mode = config.get_int("Mode").unwrap_or(1);
            let val = match mode {
                2 => format!("{stress:.0} SU"),
                3 => format!("{cap:.0} SU"),
                4 => format!("{:.0} SU", (cap - stress).max(0.0)),
                _ => {
                    let pct = if cap > 0.0 {
                        (stress / cap * 100.0).clamp(0.0, 999.0)
                    } else {
                        0.0
                    };
                    format!("{pct:.0}%")
                }
            };
            vec![with_label(val)]
        }
        "time_of_day" | "cuckoo_clock_source_time_of_day" => {
            let day_time = world
                .level_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .time_of_day
                % 24000;
            let total_minutes = ((day_time + 6000) % 24000) * 60 / 1000;
            let hours = (total_minutes / 60) % 24;
            let mins = (total_minutes % 60) / 5 * 5;
            let use_24 = config.get_int("Cycle").unwrap_or(0) != 0;
            let text = if use_24 {
                format!("{hours:02}:{mins:02}")
            } else {
                let h12 = if hours % 12 == 0 { 12 } else { hours % 12 };
                let suf = if hours < 12 { "AM" } else { "PM" };
                format!("{h12}:{mins:02} {suf}")
            };
            vec![with_label(text)]
        }
        "stopwatch" | "cuckoo_clock_source_stop_watch" => {
            let age = world
                .level_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .world_age;
            let start = config.get_long("StartTime").unwrap_or(age);
            let secs = (age - start).max(0) / 20;
            let h = secs / 3600;
            let m = (secs % 3600) / 60;
            let s = secs % 60;
            let text = if h > 0 {
                format!("{h:02}:{m:02}:{s:02}")
            } else {
                format!("{m:02}:{s:02}")
            };
            vec![with_label(text)]
        }
        "redstone_power" | "redstone_power_display_source" => {
            let mut power = 0u8;
            for dir in BlockDirection::all() {
                let n = src_pos.offset(dir.to_offset());
                let (b, st) = world.get_block_and_state(&n);
                power = power.max(get_redstone_power(b, st, world, &n, dir));
            }
            vec![with_label(power.to_string())]
        }
        "nixie_tube" | "nixie_tube_source" => {
            let text = nixie_at(world, src_pos).map_or_else(String::new, |n| n.displayed_string());
            vec![with_label(text)]
        }
        "fill_level" | "stockpile_switch_source_fill_level" => {
            let text = observers::switch_at(world, src_pos)
                .and_then(|sw| sw.fill_level())
                .map_or_else(
                    || "0%".to_owned(),
                    |(cur, min, max)| {
                        let pct = ((cur - min) as f32 / (max - min).max(1) as f32 * 100.0)
                            .clamp(0.0, 100.0);
                        format!("{pct:.0}%")
                    },
                );
            vec![with_label(text)]
        }
        "count_items" | "content_observer_source_count_items" => {
            let n =
                observers::observer_at(world, src_pos).map_or(0, |o| o.count_matching_items(world));
            vec![with_label(n.to_string())]
        }
        "count_fluids" | "content_observer_source_count_fluids" => {
            let mb = observers::observer_at(world, src_pos)
                .map_or(0, |o| o.count_matching_fluids(world));
            vec![with_label(format!("{mb} mB"))]
        }
        "boiler" | "fluid_tank_source_boiler_status" => tank::tank_at(world, src_pos).map_or_else(
            || vec!["Boiler: Idle".to_owned()],
            |t| {
                let (active, heated, eff) = t.boiler_status(world);
                let status = if !active {
                    "Idle"
                } else if heated {
                    "Active"
                } else {
                    "Passive"
                };
                vec![
                    format!("Boiler: {status}"),
                    format!("Size: {}", t.boiler_size()),
                    format!("Eff: {:.0}%", eff * 100.0),
                ]
            },
        ),
        "item_names" => {
            let text = inventory::handler_at(world, src_pos)
                .and_then(|h| {
                    (0..h.slots())
                        .map(|s| h.stack_in_slot(s))
                        .find(|s| !s.is_empty())
                        .map(|s| s.item.registry_key.to_owned())
                })
                .unwrap_or_default();
            vec![with_label(text)]
        }
        _ => vec![with_label(String::new())],
    }
}

fn target_type_id(world: &World, target_pos: &BlockPos) -> Option<&'static str> {
    let block = world.get_block(target_pos);
    if block.name == DISPLAY_BOARD {
        Some("create:display_board")
    } else if is_nixie_block(block.name) {
        Some("create:nixie_tube")
    } else if block.name.contains("sign") {
        Some("create:sign")
    } else if block.id == Block::LECTERN.id {
        Some("create:lectern")
    } else {
        None
    }
}

fn write_to_display_target(
    world: &Arc<World>,
    target_pos: &BlockPos,
    start_line: usize,
    lines: &[String],
) -> bool {
    let block = world.get_block(target_pos);
    if block.name == DISPLAY_BOARD
        && let Some(be) = flap_display_at(world, target_pos)
        && let Some(ctrl) = be.find_controller(world)
    {
        if !ctrl.is_running() {
            return false;
        }
        let mut wrote = false;
        for (i, text) in lines.iter().enumerate() {
            wrote |= ctrl.apply_text_line(world, start_line + i, text, true);
        }
        return wrote;
    }

    if is_nixie_block(block.name)
        && let Some(first) = lines.first()
    {
        let json = json_literal(first);
        let row = walk_nixies(world, *target_pos);
        for (i, p) in row.into_iter().enumerate() {
            if let Some(nixie) = nixie_at(world, &p) {
                nixie.display_custom_text(world, &json, i as i32);
            }
        }
        return true;
    }

    if let Some(be) = world.get_block_entity(target_pos) {
        if let Some(sign) = be.as_any().downcast_ref::<SignBlockEntity>() {
            let mut front = sign
                .front_text
                .messages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut back = sign
                .back_text
                .messages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (i, text) in lines.iter().enumerate() {
                let row = start_line + i;
                if row < 4 {
                    let truncated: Box<str> = text.chars().take(15).collect::<String>().into();
                    front[row] = truncated.clone();
                    back[row] = truncated;
                }
            }
            drop(front);
            drop(back);
            world.update_block_entity(&be);
            return true;
        }
        if let Some(lectern) = be.as_any().downcast_ref::<LecternBlockEntity>() {
            let mut book = lectern
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if book.item.id == Item::WRITABLE_BOOK.id || book.item.id == Item::WRITTEN_BOOK.id {
                let mut written = ItemStack::new(1, &Item::WRITTEN_BOOK);
                let pages: Vec<TextComponent> = lines
                    .iter()
                    .take(50)
                    .map(|l| TextComponent::text(l.clone()))
                    .collect();
                written.set_data_component(WrittenBookContentImpl {
                    title: "Printed Book".to_owned(),
                    author: "Data Gatherer".to_owned(),
                    pages,
                });
                *book = written;
                drop(book);
                world.update_block_entity(&be);
                return true;
            }
        }
    }
    false
}

impl BlockEntity for DisplayLinkBlockEntity {
    fn resource_location(&self) -> &'static str {
        DISPLAY_LINK
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let should_refresh = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            d.refresh_ticks += 1;
            let interval = match d.source_id.as_deref() {
                Some("create:stopwatch" | "cuckoo_clock_source_stop_watch") => 20,
                _ => 100,
            };
            if d.refresh_ticks >= interval {
                d.refresh_ticks = 0;
                true
            } else {
                false
            }
        };
        if should_refresh {
            self.update_gathered_data(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inventory::write_block_pos(nbt, "TargetOffset", d.target_offset);
        nbt.put_int("TargetLine", d.target_line);
        if let Some(ref sid) = d.source_id {
            let mut src = d.source_config.clone();
            src.put_string("Id", sid.clone());
            nbt.put_compound("Source", src);
        }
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
        if self.pulse.swap(false, Ordering::Relaxed) {
            nbt.put_bool("Pulse", true);
        }
        Some(nbt)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[must_use]
pub fn display_link_at(world: &World, pos: &BlockPos) -> Option<Arc<DisplayLinkBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// C2S `create:configure_data_gatherer` (`DisplayLinkConfigurationPacket`).
pub fn handle_configure_data_gatherer(player: &Player, mut data: &[u8]) {
    if matches!(
        player.gamemode.load(),
        pumpkin_util::GameMode::Spectator | pumpkin_util::GameMode::Adventure
    ) {
        return;
    }
    let Ok(pos) = data.get_i64_be().map(BlockPos::from_i64) else {
        return;
    };
    let config = match data.get_nbt_with_version(&JavaMinecraftVersion::V_1_21) {
        Ok(Some(NbtTag::Compound(c))) => c,
        Ok(_) => NbtCompound::new(),
        Err(_) => return,
    };
    let Ok(target_line) = data.get_var_int().map(|v| v.0) else {
        return;
    };
    if player
        .get_entity()
        .pos
        .load()
        .squared_distance_to_vec(&pos.to_centered_f64())
        > 400.0
    {
        return;
    }
    let world = player.world();
    if let Some(link) = display_link_at(&world, &pos) {
        link.configure(&world, config, target_line);
    }
}

/// Create's `DisplayLinkBlock` (`create:display_link`).
pub struct DisplayLinkBlock;

impl BlockMetadata for DisplayLinkBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[DISPLAY_LINK])
    }
}

impl BlockBehaviour for DisplayLinkBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args.direction.opposite();
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing)), ("powered", "false")],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(DisplayLinkBlockEntity::new(*args.position)));
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let facing = facing_of(state).unwrap_or(BlockDirection::North);
        let mut powered = false;
        for dir in BlockDirection::all() {
            if dir == facing.opposite() {
                continue;
            }
            let n = args.position.offset(dir.to_offset());
            let (b, st) = args.world.get_block_and_state(&n);
            if get_redstone_power(b, st, args.world, &n, dir) > 0 {
                powered = true;
                break;
            }
        }
        let was_powered = flag(state, "powered");
        if powered != was_powered {
            let next = set_props(args.block, state, &[("powered", bool_str(powered))]);
            args.world
                .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
            if !powered && let Some(link) = display_link_at(args.world, args.position) {
                link.update_gathered_data(args.world);
            }
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }
}

/// Create's `DisplayLinkBlockItem` (`ClickToLinkBlockItem`): first click selects target,
/// second click places the display link pointing at that target.
pub struct DisplayLinkItem;

impl ItemMetadata for DisplayLinkItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("create", &[DISPLAY_LINK])
    }
}

impl ItemBehaviour for DisplayLinkItem {
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &crate::server::Server,
    ) -> BlockActionResult {
        let Some(comp_id) = mods::data_component_type_id(CLICK_TO_LINK_DATA) else {
            return BlockActionResult::Pass;
        };
        let world = player.world();
        if player.get_entity().is_sneaking() {
            item.remove_modded_component(comp_id);
            return BlockActionResult::Success;
        }
        if let Some(NbtTag::Compound(sel)) = item.get_modded_component(comp_id).cloned()
            && let Some(target) = inventory::read_block_pos(&sel, "selected_pos")
        {
            let place_pos = location.offset(face.to_offset());
            let dist_sq = place_pos
                .to_centered_f64()
                .squared_distance_to_vec(&target.to_centered_f64());
            if dist_sq <= DISPLAY_LINK_RANGE * DISPLAY_LINK_RANGE
                && world.get_block_state(&place_pos).replaceable()
                && let Some(link_block) = Block::from_registry_key(DISPLAY_LINK)
            {
                let next = set_props(
                    link_block,
                    link_block.default_state.id,
                    &[("facing", direction_name(face)), ("powered", "false")],
                );
                world.set_block_state(&place_pos, next, BlockFlags::NOTIFY_ALL);
                if let Some(link) = display_link_at(&world, &place_pos) {
                    link.set_target_offset(&world, BlockPos(target.0 - place_pos.0));
                    let _ = target_type_id(&world, &target);
                    link.update_gathered_data(&world);
                }
                item.remove_modded_component(comp_id);
                if player.gamemode.load() != pumpkin_util::GameMode::Creative {
                    item.decrement(1);
                }
                return BlockActionResult::Success;
            }
            return BlockActionResult::Consume;
        }
        let mut data = NbtCompound::new();
        inventory::write_block_pos(&mut data, "selected_pos", location);
        data.put_string("selected_dim", world.dimension.minecraft_name.to_owned());
        item.set_modded_component(comp_id, NbtTag::Compound(data));
        player.send_system_message(&TextComponent::translate("create.display_link.set", []));
        BlockActionResult::Success
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Registers the display blocks.
pub fn register_blocks(blocks: &mut crate::block::registry::BlockRegistry) {
    blocks.register(NixieTubeBlock);
    blocks.register(FlapDisplayBlock);
    blocks.register(DisplayLinkBlock);
}

/// Factory helpers for `create:nixie_tube`, `create:display_link`, `create:flap_display`.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        NIXIE_TUBE => Some(Arc::new(NixieTubeBlockEntity::new(position))),
        DISPLAY_LINK => Some(Arc::new(DisplayLinkBlockEntity::new(position))),
        FLAP_DISPLAY_BE => Some(Arc::new(FlapDisplayBlockEntity::new(position))),
        _ => None,
    }
}

#[must_use]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    match kind {
        NIXIE_TUBE => Some(Arc::new(NixieTubeBlockEntity::read(nbt, position))),
        DISPLAY_LINK => Some(Arc::new(DisplayLinkBlockEntity::read(nbt, position))),
        FLAP_DISPLAY_BE => Some(Arc::new(FlapDisplayBlockEntity::read(nbt, position))),
        _ => None,
    }
}
