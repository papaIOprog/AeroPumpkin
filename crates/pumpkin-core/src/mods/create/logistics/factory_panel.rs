//! Create's factory gauge (`create:factory_gauge` / `create:factory_panel`).
//!
//! Up to four quadrant gauges per block monitor stock-network levels, restock
//! an attached packager or request recipe inputs from upstream gauges, track
//! promised deliveries, and emit redstone signals when satisfied.
//!
//! Ported from `com.simibubi.create.content.logistics.factoryBoard`
//! (`FactoryPanelBlock`, `FactoryPanelBlockEntity`, `FactoryPanelBehaviour`,
//! `FactoryPanelConnection`, `FactoryPanelPosition`,
//! `FactoryPanelConfigurationPacket`, `FactoryPanelConnectionPacket`,
//! `FactoryPanelEffectPacket`, `FactoryPanelSetItemMenu`)
//! (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex, Weak};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
    SharedScreenHandler,
};
use pumpkin_inventory::slot::NormalSlot;
use pumpkin_inventory::{Clearable, Inventory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use pumpkin_world::world::BlockFlags;
use uuid::Uuid;

use super::filter;
use super::inventory::{self, SlotBuffer};
use super::package::BigItemStack;
use super::packager;
use super::redstone_requester::GhostSlot;
use super::stock_link::{self, RequestType};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetRedstonePowerArgs, OnPlaceArgs,
    OnShortInteractArgs, OnStateReplacedArgs, PlacedArgs, PlayerPlacedArgs, SetValueSettingsArgs,
    UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::mods::create::decoration::{bool_str, direction_name, set_props};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::packets::{read_block_pos, write_block_pos};
use crate::world::World;

/// `AllBlocks.FACTORY_GAUGE`.
pub const FACTORY_GAUGE: &str = "create:factory_gauge";
/// `AllBlockEntityTypes.FACTORY_PANEL`.
pub const FACTORY_PANEL_BE: &str = "create:factory_panel";
/// `AllMenuTypes.FACTORY_PANEL_SET_ITEM`.
const SET_ITEM_MENU: &str = "create:factory_panel_set_item";
/// C2S `AllPackets.CONFIGURE_FACTORY_PANEL`.
pub const CONFIGURE_FACTORY_PANEL: &str = "create:configure_factory_panel";
/// C2S `AllPackets.CONNECT_FACTORY_PANEL`.
pub const CONNECT_FACTORY_PANEL: &str = "create:connect_factory_panel";
/// S2C `AllPackets.FACTORY_PANEL_EFFECT`.
pub const FACTORY_PANEL_EFFECT: &str = "create:factory_panel_effect";

/// Default factory gauge request interval (`factoryGaugeTimer = 100` ticks).
const GAUGE_TIMER: i32 = 100;

/// `FactoryPanelBlock.PanelSlot`: the 4 quadrants on one gauge block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelSlot {
    TopLeft = 0,
    TopRight = 1,
    BottomLeft = 2,
    BottomRight = 3,
}

impl PanelSlot {
    const ALL: [Self; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    #[must_use]
    pub const fn from_ordinal(ord: i32) -> Option<Self> {
        match ord {
            0 => Some(Self::TopLeft),
            1 => Some(Self::TopRight),
            2 => Some(Self::BottomLeft),
            3 => Some(Self::BottomRight),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "top_left" => Some(Self::TopLeft),
            "top_right" => Some(Self::TopRight),
            "bottom_left" => Some(Self::BottomLeft),
            "bottom_right" => Some(Self::BottomRight),
            _ => None,
        }
    }

    #[must_use]
    pub const fn nbt_name(self) -> &'static str {
        match self {
            Self::TopLeft => "top_left",
            Self::TopRight => "top_right",
            Self::BottomLeft => "bottom_left",
            Self::BottomRight => "bottom_right",
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// `FactoryPanelPosition`: block pos + quadrant slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PanelPos {
    pub pos: BlockPos,
    pub slot: PanelSlot,
}

impl PanelPos {
    fn write_nbt(self) -> NbtCompound {
        let mut c = NbtCompound::new();
        inventory::write_block_pos(&mut c, "pos", self.pos);
        c.put_string("slot", self.slot.nbt_name().to_owned());
        c
    }

    fn read_nbt(c: &NbtCompound) -> Option<Self> {
        let pos = inventory::read_block_pos(c, "pos")?;
        let slot = PanelSlot::from_name(c.get_string("slot")?)?;
        Some(Self { pos, slot })
    }

    fn decode(rest: &mut &[u8]) -> Option<Self> {
        let pos = read_block_pos(rest, 0)?;
        *rest = rest.get(8..)?;
        let ord = VarInt::decode(rest).ok()?.0;
        let slot = PanelSlot::from_ordinal(ord)?;
        Some(Self { pos, slot })
    }

    fn encode(self, buf: &mut Vec<u8>) -> bool {
        write_block_pos(buf, self.pos).is_ok()
            && buf.write_var_int(&VarInt(self.slot as i32)).is_ok()
    }
}

/// `FactoryPanelConnection`: incoming connection to a gauge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PanelConnection {
    from: PanelPos,
    amount: i32,
    arrow_bending: i32,
}

impl PanelConnection {
    fn write_nbt(self) -> NbtCompound {
        let mut c = NbtCompound::new();
        c.put_compound("position", self.from.write_nbt());
        c.put_int("amount", self.amount);
        c.put_int("arrow_bending", self.arrow_bending);
        c
    }

    fn read_nbt(c: &NbtCompound) -> Option<Self> {
        Some(Self {
            from: PanelPos::read_nbt(c.get_compound("position")?)?,
            amount: c.get_int("amount").unwrap_or(1).max(1),
            arrow_bending: c.get_int("arrow_bending").unwrap_or(0),
        })
    }
}

#[derive(Clone)]
struct RequestPromise {
    ticks_existed: i32,
    stack: BigItemStack,
}

/// State of one quadrant (`FactoryPanelBehaviour`).
#[derive(Clone)]
struct PanelData {
    active: bool,
    network: Uuid,
    filter: ItemStack,
    count: i32,
    up_to: bool,
    timer: i32,
    last_level: i32,
    last_promised: i32,
    satisfied: bool,
    promised_satisfied: bool,
    waiting: bool,
    redstone_powered: bool,
    targeting: Vec<PanelPos>,
    targeted_by: Vec<PanelConnection>,
    recipe_address: String,
    recipe_output: i32,
    promise_clearing_interval: i32,
    craft: Vec<ItemStack>,
    promises: Vec<RequestPromise>,
}

impl Default for PanelData {
    fn default() -> Self {
        Self {
            active: false,
            network: Uuid::new_v4(),
            filter: ItemStack::EMPTY.clone(),
            count: 0,
            up_to: true,
            timer: GAUGE_TIMER,
            last_level: 0,
            last_promised: 0,
            satisfied: true,
            promised_satisfied: true,
            waiting: false,
            redstone_powered: false,
            targeting: Vec::new(),
            targeted_by: Vec::new(),
            recipe_address: String::new(),
            recipe_output: 1,
            promise_clearing_interval: -1,
            craft: Vec::new(),
            promises: Vec::new(),
        }
    }
}

impl PanelData {
    fn demand(&self) -> i32 {
        if self.up_to {
            self.count
        } else {
            self.count * i32::from(self.filter.get_max_stack_size().max(1))
        }
    }

    const fn expiry_ticks(&self) -> Option<i32> {
        match self.promise_clearing_interval {
            i if i < 0 => None,
            0 => Some(600),
            m => Some(m * 1200),
        }
    }

    fn promised_total(&self) -> i32 {
        self.promises
            .iter()
            .filter(|p| p.stack.stack.item.id == self.filter.item.id)
            .map(|p| p.stack.count)
            .sum()
    }

    fn write_nbt(&self, restocker: bool) -> NbtCompound {
        let mut c = NbtCompound::new();
        let mut f = NbtCompound::new();
        if !self.filter.is_empty() {
            self.filter.write_item_stack(&mut f);
        }
        c.put_compound("Filter", f);
        c.put_int("FilterAmount", self.count);
        c.put_bool("UpTo", self.up_to);
        c.put_int("Timer", self.timer);
        c.put_int("LastLevel", self.last_level);
        c.put_int("LastPromised", self.last_promised);
        c.put_int("LastUnloadedLinks", 0);
        c.put_bool("Satisfied", self.satisfied);
        c.put_bool("PromisedSatisfied", self.promised_satisfied);
        c.put_bool("Waiting", self.waiting);
        c.put_bool("RedstonePowered", self.redstone_powered);
        c.put(
            "Targeting",
            NbtTag::List(
                self.targeting
                    .iter()
                    .map(|p| NbtTag::Compound(p.write_nbt()))
                    .collect(),
            ),
        );
        c.put(
            "TargetedBy",
            NbtTag::List(
                self.targeted_by
                    .iter()
                    .map(|conn| NbtTag::Compound(conn.write_nbt()))
                    .collect(),
            ),
        );
        c.put("TargetedByLinks", NbtTag::List(Vec::new()));
        c.put_string("RecipeAddress", self.recipe_address.clone());
        c.put_int("RecipeOutput", self.recipe_output);
        c.put_int("PromiseClearingInterval", self.promise_clearing_interval);
        c.put_uuid("Freq", self.network);
        c.put(
            "Craft",
            NbtTag::List(
                self.craft
                    .iter()
                    .map(|s| {
                        let mut item = NbtCompound::new();
                        if !s.is_empty() {
                            s.write_item_stack(&mut item);
                        }
                        NbtTag::Compound(item)
                    })
                    .collect(),
            ),
        );
        if restocker {
            let mut promises = NbtCompound::new();
            let list: Vec<NbtTag> = self
                .promises
                .iter()
                .map(|p| {
                    let mut entry = NbtCompound::new();
                    entry.put_int("ticks_existed", p.ticks_existed);
                    let mut big = NbtCompound::new();
                    let mut s = NbtCompound::new();
                    p.stack.stack.write_item_stack(&mut s);
                    big.put_compound("item_stack", s);
                    big.put_int("count", p.stack.count);
                    entry.put_compound("promised_stack", big);
                    NbtTag::Compound(entry)
                })
                .collect();
            promises.put("List", NbtTag::List(list));
            c.put_compound("Promises", promises);
        }
        c
    }

    fn read_nbt(c: &NbtCompound) -> Self {
        let mut p = Self {
            active: true,
            ..Self::default()
        };
        if let Some(f) = c.get_compound("Filter")
            && let Some(stack) = ItemStack::read_item_stack(f)
        {
            p.filter = stack;
        }
        p.count = c.get_int("FilterAmount").unwrap_or(0).max(0);
        p.up_to = c.get_bool("UpTo").unwrap_or(true);
        p.timer = c.get_int("Timer").unwrap_or(GAUGE_TIMER);
        p.last_level = c.get_int("LastLevel").unwrap_or(0);
        p.last_promised = c.get_int("LastPromised").unwrap_or(0);
        p.satisfied = c.get_bool("Satisfied").unwrap_or(true);
        p.promised_satisfied = c.get_bool("PromisedSatisfied").unwrap_or(true);
        p.waiting = c.get_bool("Waiting").unwrap_or(false);
        p.redstone_powered = c.get_bool("RedstonePowered").unwrap_or(false);
        if let Some(list) = c.get_list("Targeting") {
            p.targeting = list
                .iter()
                .filter_map(|t| PanelPos::read_nbt(t.extract_compound()?))
                .collect();
        }
        if let Some(list) = c.get_list("TargetedBy") {
            p.targeted_by = list
                .iter()
                .filter_map(|t| PanelConnection::read_nbt(t.extract_compound()?))
                .collect();
        }
        if let Some(addr) = c.get_string("RecipeAddress") {
            addr.clone_into(&mut p.recipe_address);
        }
        p.recipe_output = c.get_int("RecipeOutput").unwrap_or(1).max(1);
        p.promise_clearing_interval = c.get_int("PromiseClearingInterval").unwrap_or(-1);
        if let Some(freq) = c.get_uuid("Freq") {
            p.network = freq;
        }
        if let Some(craft) = c.get_list("Craft") {
            p.craft = craft
                .iter()
                .map(|t| {
                    t.extract_compound()
                        .and_then(ItemStack::read_item_stack)
                        .unwrap_or_else(|| ItemStack::EMPTY.clone())
                })
                .collect();
        }
        if let Some(promises) = c
            .get_compound("Promises")
            .and_then(|pr| pr.get_list("List"))
        {
            p.promises = promises
                .iter()
                .filter_map(|t| {
                    let e = t.extract_compound()?;
                    let big = e.get_compound("promised_stack")?;
                    let stack = ItemStack::read_item_stack(big.get_compound("item_stack")?)?;
                    Some(RequestPromise {
                        ticks_existed: e.get_int("ticks_existed").unwrap_or(0),
                        stack: BigItemStack {
                            stack,
                            count: big.get_int("count").unwrap_or(1).max(1),
                        },
                    })
                })
                .collect();
        }
        p
    }
}

struct PanelBlockState {
    restocker: bool,
    panels: [PanelData; 4],
    lazy_countdown: i32,
}

impl Default for PanelBlockState {
    fn default() -> Self {
        Self {
            restocker: false,
            panels: [
                PanelData {
                    active: true,
                    ..PanelData::default()
                },
                PanelData::default(),
                PanelData::default(),
                PanelData::default(),
            ],
            lazy_countdown: 0,
        }
    }
}

/// Create's `FactoryPanelBlockEntity` (`create:factory_panel`).
pub struct FactoryPanelBlockEntity {
    position: BlockPos,
    state: Mutex<PanelBlockState>,
}

impl FactoryPanelBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            state: Mutex::new(PanelBlockState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let be = Self::new(position);
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.restocker = nbt.get_bool("Restocker").unwrap_or(false);
        let mut any_saved = false;
        for slot in PanelSlot::ALL {
            if let Some(panel_nbt) = nbt.get_compound(slot.nbt_name()) {
                s.panels[slot.index()] = PanelData::read_nbt(panel_nbt);
                any_saved = true;
            } else {
                s.panels[slot.index()].active = false;
            }
        }
        if !any_saved {
            s.panels[0].active = true;
        }
        drop(s);
        be
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    /// Detects if this factory gauge is attached directly to a `create:packager`
    /// (not a repackager), switching into Restocker mode.
    fn check_restocker(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let attached_dir = attached_direction(state);
        let behind = self.position.offset(attached_dir.to_offset());
        let is_packager = world.get_block(&behind).name == packager::PACKAGER;
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.restocker != is_packager {
            s.restocker = is_packager;
            drop(s);
            self.sync(world);
        }
    }

    /// Sets network, filter, count, and target address on `slot` (used by config
    /// packets and tests).
    pub fn configure_slot(
        &self,
        world: &Arc<World>,
        slot: PanelSlot,
        network: Option<Uuid>,
        filter_item: Option<ItemStack>,
        count: Option<i32>,
        address: Option<String>,
    ) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = &mut s.panels[slot.index()];
        p.active = true;
        if let Some(net) = network {
            p.network = net;
        }
        if let Some(item) = filter_item {
            p.filter = item;
        }
        if let Some(cnt) = count {
            p.count = cnt.max(0);
        }
        if let Some(addr) = address {
            p.recipe_address = addr;
        }
        drop(s);
        self.sync(world);
    }

    fn is_any_satisfied_output(&self) -> bool {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.panels
            .iter()
            .any(|p| p.active && p.count > 0 && !p.filter.is_empty() && p.satisfied)
    }

    #[expect(clippy::too_many_lines)]
    fn tick_panels(&self, world: &Arc<World>) {
        // Lazy check for restocker mode every 20 ticks.
        let run_lazy = {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.lazy_countdown += 1;
            if s.lazy_countdown >= 20 {
                s.lazy_countdown = 0;
                true
            } else {
                false
            }
        };
        if run_lazy {
            self.check_restocker(world);
        }

        let restocker = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restocker;
        let state_id = world.get_block_state_id(&self.position);
        let attached_pos = self
            .position
            .offset(attached_direction(state_id).to_offset());

        let mut any_changed = false;
        for slot in PanelSlot::ALL {
            let snapshot = {
                let s = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let p = &s.panels[slot.index()];
                if !p.active || p.filter.is_empty() {
                    continue;
                }
                p.clone()
            };

            let in_storage = if restocker {
                packager::packager_at(world, &attached_pos).map_or(0, |pkg| {
                    pkg.get_available_items(world)
                        .get_count_of(&snapshot.filter)
                })
            } else {
                stock_link::summary_of_network(world, snapshot.network)
                    .get_count_of(&snapshot.filter)
            };

            let demand = snapshot.demand();
            let (should_request, new_promised) = {
                let mut s = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let p = &mut s.panels[slot.index()];
                // Expire old promises.
                let expiry = p.expiry_ticks();
                for pr in &mut p.promises {
                    pr.ticks_existed += 1;
                }
                if let Some(max_ticks) = expiry {
                    p.promises.retain(|pr| pr.ticks_existed < max_ticks);
                }
                // Deduct fulfilled promises once storage catches up.
                if in_storage >= demand {
                    p.promises.clear();
                }
                let promised = p.promised_total();
                let sat = in_storage >= demand;
                let prom_sat = in_storage + promised >= demand;
                if p.last_level != in_storage
                    || p.last_promised != promised
                    || p.satisfied != sat
                    || p.promised_satisfied != prom_sat
                {
                    p.last_level = in_storage;
                    p.last_promised = promised;
                    p.satisfied = sat;
                    p.promised_satisfied = prom_sat;
                    any_changed = true;
                }
                let can_req = (restocker || !p.targeted_by.is_empty())
                    && demand > 0
                    && !sat
                    && !prom_sat
                    && !p.redstone_powered
                    && !p.recipe_address.is_empty();
                let mut fire = false;
                if can_req {
                    if p.timer > 0 {
                        p.timer -= 1;
                    } else {
                        p.timer = GAUGE_TIMER;
                        fire = true;
                    }
                }
                (fire, promised)
            };

            if should_request {
                if restocker {
                    self.try_restock(world, slot, in_storage, new_promised, demand);
                } else {
                    self.try_recipe_request(world, slot);
                }
                any_changed = true;
            }
        }

        // Update block `powered` state from satisfied gauges.
        let want_powered = self.is_any_satisfied_output();
        let cur_powered = mods::state_prop(state_id, "powered") == Some("true");
        if want_powered != cur_powered {
            let block = Block::from_state_id(state_id);
            let next = set_props(block, state_id, &[("powered", bool_str(want_powered))]);
            world.set_block_state(&self.position, next, BlockFlags::NOTIFY_ALL);
            world.update_neighbors(&self.position, None);
        }
        if any_changed {
            self.sync(world);
        }
    }

    fn try_restock(
        &self,
        world: &Arc<World>,
        slot: PanelSlot,
        in_storage: i32,
        promised: i32,
        demand: i32,
    ) {
        let (network, filter_item, address) = {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let p = &s.panels[slot.index()];
            (p.network, p.filter.clone(), p.recipe_address.clone())
        };
        let available = stock_link::summary_of_network(world, network).get_count_of(&filter_item);
        let max_order = i32::from(filter_item.get_max_stack_size().max(1)) * 9;
        let needed = (demand - promised - in_storage)
            .clamp(0, max_order)
            .min(available);
        if needed <= 0 {
            return;
        }
        let order = [BigItemStack {
            stack: filter_item.copy_with_count(1),
            count: needed,
        }];
        if stock_link::broadcast_package_request(
            world,
            network,
            RequestType::Restock,
            &order,
            None,
            &address,
        ) {
            let mut s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.panels[slot.index()].promises.push(RequestPromise {
                ticks_existed: 0,
                stack: BigItemStack {
                    stack: filter_item.copy_with_count(1),
                    count: needed,
                },
            });
        }
    }

    fn try_recipe_request(&self, world: &Arc<World>, slot: PanelSlot) {
        let (targeted_by, filter_item, output_count, address) = {
            let s = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let p = &s.panels[slot.index()];
            (
                p.targeted_by.clone(),
                p.filter.clone(),
                p.recipe_output,
                p.recipe_address.clone(),
            )
        };
        let to_pos = PanelPos {
            pos: self.position,
            slot,
        };
        let mut inputs: Vec<(PanelPos, Uuid, ItemStack, i32)> = Vec::new();
        for conn in &targeted_by {
            let Some(src_be) = panel_at(world, &conn.from.pos) else {
                send_panel_effect(world, conn.from, to_pos, false);
                return;
            };
            let (src_net, src_item) = {
                let s = src_be
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let sp = &s.panels[conn.from.slot.index()];
                (sp.network, sp.filter.clone())
            };
            if src_item.is_empty() {
                send_panel_effect(world, conn.from, to_pos, false);
                return;
            }
            let avail = stock_link::summary_of_network(world, src_net).get_count_of(&src_item);
            if avail < conn.amount {
                send_panel_effect(world, conn.from, to_pos, false);
                return;
            }
            inputs.push((conn.from, src_net, src_item, conn.amount));
        }

        // All inputs are available -> dispatch package requests per input network.
        for (from, net, item, amount) in inputs {
            let order = [BigItemStack {
                stack: item.copy_with_count(1),
                count: amount,
            }];
            let ok = stock_link::broadcast_package_request(
                world,
                net,
                RequestType::Restock,
                &order,
                None,
                &address,
            );
            send_panel_effect(world, from, to_pos, ok);
        }

        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.panels[slot.index()].promises.push(RequestPromise {
            ticks_existed: 0,
            stack: BigItemStack {
                stack: filter_item.copy_with_count(1),
                count: output_count,
            },
        });
    }

    fn open_set_item_menu(self: &Arc<Self>, player: &Player, slot: PanelSlot) {
        let Some(menu_id) = mods::menu_type_id(SET_ITEM_MENU) else {
            return;
        };
        let ghost = Arc::new(SlotBuffer::new(1));
        let cur = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .panels[slot.index()]
        .filter
        .clone();
        ghost.set_stack(0, cur);
        let factory = SetItemScreenFactory {
            panel: Arc::downgrade(self),
            slot,
            ghost,
        };
        let mut extra = Vec::with_capacity(12);
        let panel_pos = PanelPos {
            pos: self.position,
            slot,
        };
        if panel_pos.encode(&mut extra) {
            let _ = player.open_modded_screen(&factory, menu_id, &extra, Some(self.position));
        }
    }
}

impl BlockEntity for FactoryPanelBlockEntity {
    fn resource_location(&self) -> &'static str {
        FACTORY_PANEL_BE
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.tick_panels(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Restocker", s.restocker);
        for slot in PanelSlot::ALL {
            let p = &s.panels[slot.index()];
            if p.active {
                nbt.put_compound(slot.nbt_name(), p.write_nbt(s.restocker));
            }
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

struct SetItemScreenHandler {
    panel: Weak<FactoryPanelBlockEntity>,
    slot: PanelSlot,
    ghost: Arc<SlotBuffer>,
    behaviour: ScreenHandlerBehaviour,
}

impl ScreenHandler for SetItemScreenHandler {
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

    fn on_closed(&mut self, _player: &dyn InventoryPlayer) {}
}

struct SetItemScreenFactory {
    panel: Weak<FactoryPanelBlockEntity>,
    slot: PanelSlot,
    ghost: Arc<SlotBuffer>,
}

impl ScreenHandlerFactory for SetItemScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let mut handler = SetItemScreenHandler {
            panel: self.panel.clone(),
            slot: self.slot,
            ghost: Arc::clone(&self.ghost),
            behaviour: ScreenHandlerBehaviour::new(sync_id, None),
        };
        for row in 0..3 {
            for col in 0..9 {
                let idx = col + row * 9 + 9;
                handler.add_slot(Arc::new(NormalSlot::new(
                    Arc::clone(player_inventory) as Arc<dyn Inventory>,
                    idx,
                )));
            }
        }
        for col in 0..9 {
            handler.add_slot(Arc::new(NormalSlot::new(
                Arc::clone(player_inventory) as Arc<dyn Inventory>,
                col,
            )));
        }
        handler.add_slot(Arc::new(GhostSlot::new(
            Arc::clone(&self.ghost) as Arc<dyn Inventory>,
            0,
        )));
        Some(Arc::new(Mutex::new(handler)) as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        TextComponent::text("Factory Gauge".to_owned())
    }
}

/// Handles `create:submit_ghost_item` if the player has `FactoryPanelSetItemMenu` open.
pub(super) fn try_handle_ghost_item(player: &Arc<Player>, item: &ItemStack, slot: i32) -> bool {
    if slot != 0 || filter::is_filter_item(item) {
        return false;
    }
    let handler_arc = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let target = {
        let guard = handler_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(screen) = guard.as_any().downcast_ref::<SetItemScreenHandler>() else {
            return false;
        };
        screen.ghost.set_stack(0, item.copy_with_count(1));
        (screen.panel.upgrade(), screen.slot)
    };
    if let (Some(panel), panel_slot) = target {
        panel.configure_slot(
            &player.world(),
            panel_slot,
            None,
            Some(item.copy_with_count(1)),
            None,
            None,
        );
    }
    true
}

pub(super) fn try_clear_ghost_menu(player: &Arc<Player>) {
    let handler_arc = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let target = {
        let guard = handler_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_any()
            .downcast_ref::<SetItemScreenHandler>()
            .map(|screen| {
                screen.ghost.clear();
                (screen.panel.upgrade(), screen.slot)
            })
    };
    if let Some((Some(panel), panel_slot)) = target {
        panel.configure_slot(
            &player.world(),
            panel_slot,
            None,
            Some(ItemStack::EMPTY.clone()),
            None,
            None,
        );
    }
}

fn send_panel_effect(world: &World, from: PanelPos, to: PanelPos, success: bool) {
    let mut buf = Vec::with_capacity(24);
    if !from.encode(&mut buf) || !to.encode(&mut buf) || buf.write_bool(success).is_err() {
        return;
    }
    let packet = CCustomPayload::new(FACTORY_PANEL_EFFECT, &buf);
    world.broadcast_to_chunk(to.pos.chunk_position(), &packet);
}

/// C2S `FactoryPanelConfigurationPacket` (`create:configure_factory_panel`).
#[expect(clippy::too_many_lines)]
pub fn handle_configure(player: &Arc<Player>, data: &[u8]) {
    let mut rest = data;
    let Some(panel_pos) = PanelPos::decode(&mut rest) else {
        return;
    };
    let Ok(addr_len) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(addr_len) = usize::try_from(addr_len.0) else {
        return;
    };
    if addr_len > 256 || rest.len() < addr_len {
        return;
    }
    let Ok(address) = std::str::from_utf8(&rest[..addr_len]) else {
        return;
    };
    let address = address.to_owned();
    rest = &rest[addr_len..];

    let Ok(map_len) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(map_len) = usize::try_from(map_len.0) else {
        return;
    };
    if map_len > 64 {
        return;
    }
    let mut input_amounts = Vec::with_capacity(map_len);
    for _ in 0..map_len {
        let Some(from) = PanelPos::decode(&mut rest) else {
            return;
        };
        let Some(bytes) = rest.get(..4) else {
            return;
        };
        let Ok(arr): Result<[u8; 4], _> = bytes.try_into() else {
            return;
        };
        rest = &rest[4..];
        input_amounts.push((from, i32::from_be_bytes(arr)));
    }

    let Ok(craft_len) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(craft_len) = usize::try_from(craft_len.0) else {
        return;
    };
    if craft_len > 16 {
        return;
    }
    let mut craft = Vec::with_capacity(craft_len);
    for _ in 0..craft_len {
        let Ok(item) = ItemStackSerializer::read(&mut rest) else {
            return;
        };
        craft.push(item.to_stack());
    }

    let Ok(output_amount) = VarInt::decode(&mut rest) else {
        return;
    };
    let Ok(promise_interval) = VarInt::decode(&mut rest) else {
        return;
    };
    let Some((&has_remove, after)) = rest.split_first() else {
        return;
    };
    rest = after;
    let remove_conn = if has_remove != 0 {
        let Some(pos) = PanelPos::decode(&mut rest) else {
            return;
        };
        Some(pos)
    } else {
        None
    };
    let Some(&clear_promises) = rest.first() else {
        return;
    };
    let Some(&reset) = rest.get(1) else {
        return;
    };

    if player.is_spectator() || !player.may_build() {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&panel_pos.pos.chunk_position())
        || !world.block_within_reach(player, &panel_pos.pos, 20.0)
    {
        return;
    }
    let Some(be) = panel_at(&world, &panel_pos.pos) else {
        return;
    };

    {
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = &mut s.panels[panel_pos.slot.index()];
        if reset != 0 {
            p.recipe_address.clear();
            p.recipe_output = 1;
            p.promise_clearing_interval = -1;
            p.craft.clear();
            p.promises.clear();
            p.targeted_by.clear();
            p.targeting.clear();
            p.filter = ItemStack::EMPTY.clone();
            p.count = 0;
        } else {
            p.recipe_address = address;
            p.recipe_output = output_amount.0.max(1);
            p.promise_clearing_interval = promise_interval.0;
            p.craft = craft;
            if clear_promises != 0 {
                p.promises.clear();
            }
            for (from, amt) in input_amounts {
                if let Some(conn) = p.targeted_by.iter_mut().find(|c| c.from == from) {
                    conn.amount = amt.max(1);
                }
            }
            if let Some(rem) = remove_conn {
                p.targeted_by.retain(|c| c.from != rem);
                p.targeting.retain(|&t| t != rem);
            }
        }
    }
    if let Some(rem) = remove_conn
        && let Some(other) = panel_at(&world, &rem.pos)
    {
        let mut os = other
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let op = &mut os.panels[rem.slot.index()];
        op.targeting.retain(|&t| t != panel_pos);
        op.targeted_by.retain(|c| c.from != panel_pos);
        drop(os);
        other.sync(&world);
    }
    be.sync(&world);
}

/// C2S `FactoryPanelConnectionPacket` (`create:connect_factory_panel`).
pub fn handle_connect(player: &Arc<Player>, data: &[u8]) {
    let mut rest = data;
    let Some(from_pos) = PanelPos::decode(&mut rest) else {
        return;
    };
    let Some(to_pos) = PanelPos::decode(&mut rest) else {
        return;
    };
    let Some(&relocate) = rest.first() else {
        return;
    };
    if player.is_spectator() || !player.may_build() || relocate != 0 || from_pos == to_pos {
        return;
    }
    let world = player.world();
    if !world.level.is_chunk_loaded(&to_pos.pos.chunk_position())
        || !world.block_within_reach(player, &to_pos.pos, 40.0)
    {
        return;
    }
    let (Some(from_be), Some(to_be)) = (
        panel_at(&world, &from_pos.pos),
        panel_at(&world, &to_pos.pos),
    ) else {
        return;
    };
    let mut ts = to_be
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if ts.restocker {
        return;
    }
    let tp = &mut ts.panels[to_pos.slot.index()];
    if tp.targeted_by.len() >= 9 || tp.targeted_by.iter().any(|c| c.from == from_pos) {
        return;
    }
    tp.targeted_by.push(PanelConnection {
        from: from_pos,
        amount: 1,
        arrow_bending: 0,
    });
    drop(ts);
    let mut fs = from_be
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fp = &mut fs.panels[from_pos.slot.index()];
    if !fp.targeting.contains(&to_pos) {
        fp.targeting.push(to_pos);
    }
    drop(fs);
    from_be.sync(&world);
    to_be.sync(&world);
}

#[must_use]
pub fn panel_at(world: &World, pos: &BlockPos) -> Option<Arc<FactoryPanelBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

/// The direction pointing INTO the support block behind the gauge.
fn attached_direction(state: BlockStateId) -> BlockDirection {
    let facing = crate::mods::create::decoration::facing_of(state).unwrap_or(BlockDirection::North);
    match mods::state_prop(state, "face") {
        Some("floor") => BlockDirection::Down,
        Some("ceiling") => BlockDirection::Up,
        _ => facing.opposite(),
    }
}

/// Create's `FactoryPanelBlock` (`create:factory_gauge`).
pub struct FactoryPanelBlock;

impl BlockMetadata for FactoryPanelBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[FACTORY_GAUGE])
    }
}

impl BlockBehaviour for FactoryPanelBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let clicked_face = args.direction.opposite();
        let player_facing = args
            .player
            .get_entity()
            .get_horizontal_facing()
            .to_block_direction();
        let (face, facing) = match clicked_face {
            BlockDirection::Up => ("floor", player_facing.opposite()),
            BlockDirection::Down => ("ceiling", player_facing),
            horiz => ("wall", horiz),
        };
        set_props(
            args.block,
            args.block.default_state.id,
            &[
                ("face", face),
                ("facing", direction_name(facing)),
                ("powered", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(FactoryPanelBlockEntity::new(*args.position)));
        }
        if let Some(be) = panel_at(args.world, args.position) {
            be.check_restocker(args.world);
        }
    }

    fn player_placed(&self, args: PlayerPlacedArgs<'_>) {
        let held = args.player.inventory.held_item();
        if let Some(freq) = super::stock_link::read_tuned_freq(&held)
            && let Some(be) = panel_at(args.world, args.position)
        {
            be.configure_slot(args.world, PanelSlot::TopLeft, Some(freq), None, None, None);
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            args.world.update_neighbors(args.position, None);
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        // Behaviour indices 2..=5 map to PanelSlot 0..=3.
        let slot = PanelSlot::from_ordinal(args.behaviour - 2).unwrap_or(PanelSlot::TopLeft);
        let Some(be) = panel_at(args.world, args.position) else {
            return;
        };
        let mut s = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let p = &mut s.panels[slot.index()];
        p.count = args.settings.value.clamp(0, 100);
        p.up_to = args.settings.row == 0;
        drop(s);
        be.sync(args.world);
        feedback_sound(args.world, args.position);
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let Some(be) = panel_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        let slot = PanelSlot::TopLeft;
        let is_empty_filter = be
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .panels[slot.index()]
        .filter
        .is_empty();
        if is_empty_filter {
            if held.is_empty() {
                be.open_set_item_menu(args.player, slot);
            } else if !filter::is_filter_item(&held) {
                be.configure_slot(
                    args.world,
                    slot,
                    None,
                    Some(held.copy_with_count(1)),
                    None,
                    None,
                );
            }
            return BlockActionResult::Success;
        }
        BlockActionResult::Pass
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if mods::state_prop(args.state.id, "powered") == Some("true") {
            15
        } else {
            0
        }
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if mods::state_prop(args.state.id, "powered") == Some("true")
            && args.direction == attached_direction(args.state.id).opposite()
        {
            15
        } else {
            0
        }
    }
}
