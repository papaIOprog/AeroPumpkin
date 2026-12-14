//! Create's andesite and brass belt tunnels: split, filter, round-robin, and
//! synchronize stacks moving along parallel belts.
//!
//! Ported from `com.simibubi.create.content.logistics.tunnel`
//! (`BeltTunnelBlock`, `BeltTunnelBlockEntity`, `BrassTunnelBlock`,
//! `BrassTunnelBlockEntity`, `TunnelFlapPacket`) and
//! `BeltTunnelInteractionHandler` (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;

use super::filter::FilteringBehaviour;
use super::inventory::{self, ItemHandler};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, GetStateForNeighborUpdateArgs, NormalUseArgs,
    OnPlaceArgs, OnShortInteractArgs, OnStateReplacedArgs, PlacedArgs, SetValueSettingsArgs,
    UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::contraption::{direction_3d, direction_from_3d};
use crate::mods::create::decoration::set_props;
use crate::mods::create::kinetics::belt::{self, TransportedItemStack};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::packets::write_block_pos;
use crate::world::World;

/// `AllBlocks.ANDESITE_TUNNEL` / `AllBlockEntityTypes.ANDESITE_TUNNEL`.
pub const ANDESITE_TUNNEL: &str = "create:andesite_tunnel";
/// `AllBlocks.BRASS_TUNNEL` / `AllBlockEntityTypes.BRASS_TUNNEL`.
pub const BRASS_TUNNEL: &str = "create:brass_tunnel";
/// S2C `AllPackets.TUNNEL_FLAP`.
const TUNNEL_FLAP: &str = "create:tunnel_flap";

/// `BrassTunnelBlockEntity.SelectionMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionMode {
    #[default]
    Split,
    ForcedSplit,
    RoundRobin,
    ForcedRoundRobin,
    PreferNearest,
    Randomize,
    Synchronize,
}

impl SelectionMode {
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::ForcedSplit,
            2 => Self::RoundRobin,
            3 => Self::ForcedRoundRobin,
            4 => Self::PreferNearest,
            5 => Self::Randomize,
            6 => Self::Synchronize,
            _ => Self::Split,
        }
    }

    #[must_use]
    pub const fn index(self) -> i32 {
        match self {
            Self::Split => 0,
            Self::ForcedSplit => 1,
            Self::RoundRobin => 2,
            Self::ForcedRoundRobin => 3,
            Self::PreferNearest => 4,
            Self::Randomize => 5,
            Self::Synchronize => 6,
        }
    }
}

struct TunnelData {
    flaps: Vec<BlockDirection>,
    sides: Vec<BlockDirection>,
    pending_flaps: Vec<(BlockDirection, bool)>,
    // Brass tunnel fields:
    mode: SelectionMode,
    synced_output_active: bool,
    connected_left: bool,
    connected_right: bool,
    stack_to_distribute: ItemStack,
    stack_entered_from: Option<BlockDirection>,
    distribution_progress: f32,
    previous_index: usize,
    new_item_arrived: bool,
}

impl Default for TunnelData {
    fn default() -> Self {
        Self {
            flaps: Vec::new(),
            sides: Vec::new(),
            pending_flaps: Vec::new(),
            mode: SelectionMode::Split,
            synced_output_active: false,
            connected_left: false,
            connected_right: false,
            stack_to_distribute: ItemStack::EMPTY.clone(),
            stack_entered_from: None,
            distribution_progress: -1.0,
            previous_index: 0,
            new_item_arrived: false,
        }
    }
}

/// Create's `BeltTunnelBlockEntity` & `BrassTunnelBlockEntity`.
pub struct TunnelBlockEntity {
    position: BlockPos,
    brass: bool,
    data: Mutex<TunnelData>,
    /// Per-side filters (indexed by 0..4 horizontal directions: N, S, W, E).
    side_filters: [FilteringBehaviour; 4],
}

impl TunnelBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos, brass: bool) -> Self {
        Self {
            position,
            brass,
            data: Mutex::new(TunnelData::default()),
            side_filters: [
                FilteringBehaviour::new(),
                FilteringBehaviour::new(),
                FilteringBehaviour::new(),
                FilteringBehaviour::new(),
            ],
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos, brass: bool) -> Self {
        let tunnel = Self::new(position, brass);
        let mut d = tunnel
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = nbt.get_list("Flaps") {
            d.flaps = list
                .iter()
                .filter_map(|t| t.extract_int().and_then(direction_from_3d))
                .collect();
        }
        if let Some(list) = nbt.get_list("Sides") {
            d.sides = list
                .iter()
                .filter_map(|t| t.extract_int().and_then(direction_from_3d))
                .collect();
        }
        if brass {
            d.mode = SelectionMode::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
            d.synced_output_active = nbt.get_bool("SyncedOutput").unwrap_or(false);
            d.connected_left = nbt.get_bool("ConnectedLeft").unwrap_or(false);
            d.connected_right = nbt.get_bool("ConnectedRight").unwrap_or(false);
            if let Some(stack_nbt) = nbt.get_compound("StackToDistribute")
                && let Some(stack) = ItemStack::read_item_stack(stack_nbt)
            {
                d.stack_to_distribute = stack;
            }
            d.stack_entered_from = nbt
                .get_string("StackEnteredFrom")
                .and_then(crate::mods::create::contraption::elevator::direction_enum);
            d.distribution_progress = nbt.get_float("DistributionProgress").unwrap_or(-1.0);
            d.previous_index = nbt.get_int("PreviousIndex").unwrap_or(0).max(0) as usize;
            if let Some(filters) = nbt.get_list("Filters") {
                for tag in filters {
                    if let Some(comp) = tag.extract_compound()
                        && let Some(dir) = comp.get_int("Side").and_then(direction_from_3d)
                        && let Some(idx) = side_index(dir)
                    {
                        tunnel.side_filters[idx].read_nbt(comp);
                    }
                }
            }
        }
        drop(d);
        tunnel
    }

    #[must_use]
    pub const fn is_brass(&self) -> bool {
        self.brass
    }

    fn filter_for(&self, side: BlockDirection) -> Option<&FilteringBehaviour> {
        side_index(side).map(|i| &self.side_filters[i])
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    /// Queues a flap animation packet for `side`.
    pub fn flap(&self, side: BlockDirection, inward: bool) {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending_flaps
            .push((side, inward));
    }

    fn flush_flaps(&self, world: &World) {
        let flaps = std::mem::take(
            &mut self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending_flaps,
        );
        if flaps.is_empty() {
            return;
        }
        let mut buf = Vec::with_capacity(12 + flaps.len() * 2);
        if write_block_pos(&mut buf, self.position).is_err()
            || buf.write_var_int(&VarInt(flaps.len() as i32)).is_err()
        {
            return;
        }
        for (dir, inward) in flaps {
            if buf.write_var_int(&VarInt(direction_3d(dir))).is_err()
                || buf.write_bool(inward).is_err()
            {
                return;
            }
        }
        let packet = CCustomPayload::new(TUNNEL_FLAP, &buf);
        world.broadcast_to_chunk(self.position.chunk_position(), &packet);
    }

    /// Recomputes `sides`, `flaps`, and brass lateral connections.
    pub fn update_connections(&self, world: &Arc<World>) {
        let state = world.get_block_state_id(&self.position);
        let axis = tunnel_axis(state);
        let (fwd, back, left, right) = axis_directions(axis);
        let mut sides = vec![fwd, back];
        let mut flaps = Vec::new();
        for dir in [fwd, back] {
            let adj = self.position.offset(dir.to_offset());
            if !is_tunnel(world.get_block(&adj)) {
                flaps.push(dir);
            }
        }
        let shape = mods::state_prop(state, "shape").unwrap_or("straight");
        if matches!(shape, "t_left" | "cross") {
            sides.push(left);
            flaps.push(left);
        }
        if matches!(shape, "t_right" | "cross") {
            sides.push(right);
            flaps.push(right);
        }
        let (connected_left, connected_right) = if self.brass {
            (
                has_brass_tunnel_with_axis(world, self.position.offset(left.to_offset()), axis),
                has_brass_tunnel_with_axis(world, self.position.offset(right.to_offset()), axis),
            )
        } else {
            (false, false)
        };
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.sides = sides;
        d.flaps = flaps;
        d.connected_left = connected_left;
        d.connected_right = connected_right;
        drop(d);
        self.sync(world);
    }

    fn has_distribution_behaviour(&self) -> bool {
        if !self.brass {
            return false;
        }
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.connected_left || d.connected_right || d.sides.len() > 2
    }

    /// Whether a brass tunnel accepts `stack` entering from `entered_from`.
    fn can_brass_accept(&self, entered_from: BlockDirection, stack: &ItemStack) -> bool {
        if !self.brass {
            return true;
        }
        if let Some(filter) = self.filter_for(entered_from)
            && !filter.test(stack)
        {
            return false;
        }
        if self.has_distribution_behaviour() {
            return self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stack_to_distribute
                .is_empty();
        }
        true
    }

    /// Buffers `stack` in a brass tunnel for group distribution.
    fn set_stack_to_distribute(
        &self,
        world: &Arc<World>,
        stack: ItemStack,
        entered_from: BlockDirection,
    ) {
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.stack_to_distribute = stack;
        d.stack_entered_from = Some(entered_from);
        d.distribution_progress = -1.0;
        d.new_item_arrived = true;
        drop(d);
        self.sync(world);
    }

    /// Collects all laterally connected brass tunnels sharing `axis`.
    fn connected_brass_group(&self, world: &Arc<World>) -> Vec<Arc<Self>> {
        let state = world.get_block_state_id(&self.position);
        let axis = tunnel_axis(state);
        let (_, _, left, right) = axis_directions(axis);
        let mut positions = vec![self.position];
        for step in [left, right] {
            let mut cursor = self.position;
            for _ in 0..32 {
                cursor = cursor.offset(step.to_offset());
                if !has_brass_tunnel_with_axis(world, cursor, axis) {
                    break;
                }
                positions.push(cursor);
            }
        }
        positions
            .into_iter()
            .filter_map(|p| tunnel_at(world, &p))
            .collect()
    }

    /// Ticks brass tunnel distribution when a moving belt sits below.
    #[expect(clippy::too_many_lines)]
    fn tick_brass(&self, world: &Arc<World>) {
        let belt_pos = self.position.down();
        let Some(belt_be) = belt::belt_at(world, &belt_pos) else {
            return;
        };
        let Some(belt_ref) = belt::as_belt(&belt_be) else {
            return;
        };
        if belt_ref.speed() == 0.0 {
            return;
        }
        let movement_facing = belt_ref.movement_facing(world);

        let (has_stack, mut progress, entered_from, mode) = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if d.stack_to_distribute.is_empty() {
                d.distribution_progress = -1.0;
                return;
            }
            if d.distribution_progress < 0.0 {
                d.distribution_progress = if d.new_item_arrived { 2.0 } else { 10.0 };
                d.new_item_arrived = false;
            } else {
                d.distribution_progress = (d.distribution_progress - 1.0).max(0.0);
            }
            (true, d.distribution_progress, d.stack_entered_from, d.mode)
        };
        if !has_stack || progress > 0.0 {
            let _ = &mut progress;
            return;
        }

        // Synchronize mode waits until every tunnel in the connected group holds a stack.
        let group = self.connected_brass_group(world);
        if mode == SelectionMode::Synchronize {
            let all_ready = group.iter().all(|t| {
                !t.data
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .stack_to_distribute
                    .is_empty()
            });
            if !all_ready {
                self.data
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .distribution_progress = -1.0;
                return;
            }
        }

        let stack = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stack_to_distribute
            .clone();

        // Gather candidate output targets across the connected brass group.
        let mut filtered_targets: Vec<(Arc<Self>, BlockDirection, BlockPos)> = Vec::new();
        let mut plain_targets: Vec<(Arc<Self>, BlockDirection, BlockPos)> = Vec::new();

        for tunnel in &group {
            let t_belt_pos = tunnel.position.down();
            let t_move = belt::belt_at(world, &t_belt_pos)
                .and_then(|b| belt::as_belt(&b).map(|br| br.movement_facing(world)))
                .unwrap_or(movement_facing);
            let t_sides = tunnel
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sides
                .clone();
            for side in t_sides {
                if tunnel.position == self.position && Some(side) == entered_from {
                    continue;
                }
                if side == t_move.opposite() {
                    continue;
                }
                let Some(filter) = tunnel.filter_for(side) else {
                    continue;
                };
                if !filter.test(&stack) {
                    continue;
                }
                let out_pos = t_belt_pos.offset(side.to_offset());
                // Check target accepts at least 1 simulated item (or open belt end).
                let ok = belt::direct_input_at(world, &out_pos).map_or(side == t_move, |direct| {
                    belt::handle_insertion_stack(
                        &direct,
                        world,
                        &stack.copy_with_count(1),
                        side,
                        true,
                    )
                    .is_empty()
                });
                if !ok {
                    continue;
                }
                if filter.filter().is_empty() {
                    plain_targets.push((Arc::clone(tunnel), side, out_pos));
                } else {
                    filtered_targets.push((Arc::clone(tunnel), side, out_pos));
                }
            }
        }

        let mut remaining = stack;
        for targets in [&filtered_targets, &plain_targets] {
            if remaining.is_empty() || targets.is_empty() {
                break;
            }
            remaining = self.distribute_to(world, remaining, targets, mode);
        }

        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        d.stack_to_distribute = remaining;
        d.distribution_progress = -1.0;
        drop(d);
        self.sync(world);
    }

    fn distribute_to(
        &self,
        world: &Arc<World>,
        mut stack: ItemStack,
        targets: &[(Arc<Self>, BlockDirection, BlockPos)],
        mode: SelectionMode,
    ) -> ItemStack {
        let count = targets.len();
        if count == 0 || stack.is_empty() {
            return stack;
        }
        let total = usize::from(stack.item_count);
        match mode {
            SelectionMode::Split | SelectionMode::ForcedSplit => {
                if mode == SelectionMode::ForcedSplit && total < count {
                    return stack;
                }
                let base = (total / count).max(1);
                let mut extra = total % count;
                for (tunnel, side, out_pos) in targets {
                    if stack.is_empty() {
                        break;
                    }
                    let want =
                        (base + usize::from(extra > 0)).min(usize::from(stack.item_count)) as u8;
                    extra = extra.saturating_sub(1);
                    let chunk = stack.copy_with_count(want);
                    let left = emit_from_tunnel(world, tunnel, *side, *out_pos, chunk);
                    let sent = want.saturating_sub(left.item_count);
                    stack.decrement(sent);
                }
            }
            SelectionMode::RoundRobin | SelectionMode::ForcedRoundRobin => {
                let idx = {
                    let mut d = self
                        .data
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let i = d.previous_index % count;
                    d.previous_index = (i + 1) % count;
                    i
                };
                let (tunnel, side, out_pos) = &targets[idx];
                stack = emit_from_tunnel(world, tunnel, *side, *out_pos, stack);
            }
            SelectionMode::Randomize => {
                let idx = rand::rng().random_range(0..count);
                let (tunnel, side, out_pos) = &targets[idx];
                stack = emit_from_tunnel(world, tunnel, *side, *out_pos, stack);
            }
            SelectionMode::PreferNearest | SelectionMode::Synchronize => {
                for (tunnel, side, out_pos) in targets {
                    if stack.is_empty() {
                        break;
                    }
                    stack = emit_from_tunnel(world, tunnel, *side, *out_pos, stack);
                }
            }
        }
        stack
    }

    fn drop_all(&self, world: &Arc<World>) {
        let stack = {
            let mut d = self
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut d.stack_to_distribute, ItemStack::EMPTY.clone())
        };
        if !stack.is_empty() {
            world.drop_stack_at(self.position.to_centered_f64(), Vector3::default(), stack);
        }
        for filter in &self.side_filters {
            filter.destroy(world, &self.position);
        }
    }
}

fn emit_from_tunnel(
    world: &Arc<World>,
    tunnel: &TunnelBlockEntity,
    side: BlockDirection,
    out_pos: BlockPos,
    stack: ItemStack,
) -> ItemStack {
    if stack.is_empty() {
        return stack;
    }
    tunnel.flap(side, false);
    if let Some(direct) = belt::direct_input_at(world, &out_pos) {
        return belt::handle_insertion_stack(&direct, world, &stack, side, false);
    }
    // Eject off an open belt end.
    let vel = side.to_offset().to_f64() * 0.125;
    world.drop_stack_at(out_pos.to_centered_f64(), vel, stack);
    ItemStack::EMPTY.clone()
}

impl ItemHandler for TunnelBlockEntity {
    fn slots(&self) -> usize {
        1
    }

    fn stack_in_slot(&self, slot: usize) -> ItemStack {
        if slot != 0 || !self.brass {
            return ItemStack::EMPTY.clone();
        }
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stack_to_distribute
            .clone()
    }

    fn insert(&self, slot: usize, stack: &ItemStack, simulate: bool) -> ItemStack {
        if slot != 0 || !self.brass || stack.is_empty() || !self.has_distribution_behaviour() {
            return stack.clone();
        }
        let mut d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !d.stack_to_distribute.is_empty() {
            return stack.clone();
        }
        if !simulate {
            d.stack_to_distribute = stack.clone();
            d.stack_entered_from = None;
            d.distribution_progress = -1.0;
            d.new_item_arrived = true;
        }
        ItemStack::EMPTY.clone()
    }

    fn extract(&self, _slot: usize, _amount: u8, _simulate: bool) -> ItemStack {
        ItemStack::EMPTY.clone()
    }

    fn slot_limit(&self, _slot: usize) -> u8 {
        64
    }

    fn is_item_valid(&self, slot: usize, _stack: &ItemStack) -> bool {
        slot == 0 && self.brass
    }
}

impl BlockEntity for TunnelBlockEntity {
    fn resource_location(&self) -> &'static str {
        if self.brass {
            BRASS_TUNNEL
        } else {
            ANDESITE_TUNNEL
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        if self.brass {
            self.tick_brass(world);
        }
        self.flush_flaps(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let d = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put(
            "Flaps",
            NbtTag::List(
                d.flaps
                    .iter()
                    .map(|&dir| NbtTag::Int(direction_3d(dir)))
                    .collect(),
            ),
        );
        nbt.put(
            "Sides",
            NbtTag::List(
                d.sides
                    .iter()
                    .map(|&dir| NbtTag::Int(direction_3d(dir)))
                    .collect(),
            ),
        );
        if self.brass {
            nbt.put_int("ScrollValue", d.mode.index());
            nbt.put_bool("SyncedOutput", d.synced_output_active);
            nbt.put_bool("ConnectedLeft", d.connected_left);
            nbt.put_bool("ConnectedRight", d.connected_right);
            let mut stack_nbt = NbtCompound::new();
            if !d.stack_to_distribute.is_empty() {
                d.stack_to_distribute.write_item_stack(&mut stack_nbt);
            }
            nbt.put_compound("StackToDistribute", stack_nbt);
            if let Some(entered) = d.stack_entered_from {
                nbt.put_string(
                    "StackEnteredFrom",
                    crate::mods::create::contraption::elevator::enum_name(entered).to_owned(),
                );
            }
            nbt.put_float("DistributionProgress", d.distribution_progress);
            nbt.put_int("PreviousIndex", d.previous_index as i32);
            let filters: Vec<NbtTag> = HORIZONTAL_SIDES
                .iter()
                .enumerate()
                .map(|(i, &dir)| {
                    let mut c = NbtCompound::new();
                    c.put_int("Side", direction_3d(dir));
                    self.side_filters[i].write_nbt(&mut c);
                    NbtTag::Compound(c)
                })
                .collect();
            nbt.put("Filters", NbtTag::List(filters));
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position, false)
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

const HORIZONTAL_SIDES: [BlockDirection; 4] = [
    BlockDirection::North,
    BlockDirection::South,
    BlockDirection::West,
    BlockDirection::East,
];

const fn side_index(dir: BlockDirection) -> Option<usize> {
    match dir {
        BlockDirection::North => Some(0),
        BlockDirection::South => Some(1),
        BlockDirection::West => Some(2),
        BlockDirection::East => Some(3),
        BlockDirection::Up | BlockDirection::Down => None,
    }
}

/// Returns the `TunnelBlockEntity` at `pos`, if present.
#[must_use]
pub fn tunnel_at(world: &World, pos: &BlockPos) -> Option<Arc<TunnelBlockEntity>> {
    inventory::downcast_block_entity(&world.get_block_entity(pos)?)
}

fn is_tunnel(block: &Block) -> bool {
    matches!(block.name, ANDESITE_TUNNEL | BRASS_TUNNEL)
}

fn tunnel_axis(state: BlockStateId) -> Axis {
    match mods::state_prop(state, "axis") {
        Some("x") => Axis::X,
        _ => Axis::Z,
    }
}

/// `(forward, backward, left, right)` for a horizontal tunnel axis.
/// Matches `BeltTunnelBlock.getTunnelState`:
/// `left = Direction.get(POSITIVE, axis).getClockWise()`.
const fn axis_directions(
    axis: Axis,
) -> (
    BlockDirection,
    BlockDirection,
    BlockDirection,
    BlockDirection,
) {
    match axis {
        Axis::X => (
            BlockDirection::East,
            BlockDirection::West,
            BlockDirection::South,
            BlockDirection::North,
        ),
        _ => (
            BlockDirection::South,
            BlockDirection::North,
            BlockDirection::West,
            BlockDirection::East,
        ),
    }
}

fn has_brass_tunnel_with_axis(world: &World, pos: BlockPos, axis: Axis) -> bool {
    let (b, s) = world.get_block_and_state(&pos);
    b.name == BRASS_TUNNEL && tunnel_axis(s.id) == axis
}

fn has_direct_input_world(world: &World, pos: &BlockPos) -> bool {
    matches!(
        world.get_block(pos).name,
        "create:belt"
            | "create:depot"
            | "create:weighted_ejector"
            | "create:chute"
            | "create:smart_chute"
            | "create:andesite_funnel"
            | "create:brass_funnel"
            | "create:andesite_belt_funnel"
            | "create:brass_belt_funnel"
            | "create:millstone"
            | "create:basin"
            | "create:crushing_wheel_controller"
    )
}

/// Computes `BeltTunnelBlock.Shape` from the belt and perpendicular neighbors below.
fn compute_tunnel_shape(world: &World, pos: &BlockPos, axis: Axis) -> &'static str {
    let (fwd, back, left, right) = axis_directions(axis);
    let below = pos.down();
    let has_left = has_direct_input_world(world, &below.offset(left.to_offset()));
    let has_right = has_direct_input_world(world, &below.offset(right.to_offset()));
    match (has_left, has_right) {
        (true, true) => "cross",
        (true, false) => "t_left",
        (false, true) => "t_right",
        (false, false) => {
            let fwd_tunnel = is_tunnel(world.get_block(&pos.offset(fwd.to_offset())));
            let back_tunnel = is_tunnel(world.get_block(&pos.offset(back.to_offset())));
            if fwd_tunnel && back_tunnel {
                "window"
            } else {
                "straight"
            }
        }
    }
}

/// `BeltTunnelInteractionHandler.flapTunnelsAndCheckIfStuck`: called by
/// `BeltInventory::tick` when an item crosses into a belt segment.
/// Returns `true` if the item is held/absorbed by a tunnel (stuck or buffered).
pub(in crate::mods::create) fn handle_belt_tunnel(
    world: &Arc<World>,
    segment_pos: BlockPos,
    movement_facing: BlockDirection,
    current: &mut TransportedItemStack,
) -> bool {
    let tunnel_pos = segment_pos.up();
    let Some(tunnel) = tunnel_at(world, &tunnel_pos) else {
        return false;
    };
    let entered_from = movement_facing.opposite();

    if tunnel.is_brass() {
        if !tunnel.can_brass_accept(entered_from, &current.stack) {
            return true;
        }
        tunnel.flap(entered_from, true);
        if tunnel.has_distribution_behaviour() {
            let taken = std::mem::replace(&mut current.stack, ItemStack::EMPTY.clone());
            tunnel.set_stack_to_distribute(world, taken, entered_from);
            return true;
        }
        return false;
    }

    // Andesite tunnel: splits 1 item to each perpendicular side when count > 1.
    tunnel.flap(entered_from, true);
    if current.stack.item_count <= 1 {
        return false;
    }
    let state = world.get_block_state_id(&tunnel_pos);
    let axis = tunnel_axis(state);
    let (_, _, left, right) = axis_directions(axis);
    let shape = mods::state_prop(state, "shape").unwrap_or("straight");
    let perp: &[BlockDirection] = match shape {
        "t_left" => &[left],
        "t_right" => &[right],
        "cross" => &[left, right],
        _ => &[],
    };
    for &side in perp {
        if current.stack.item_count <= 1 {
            break;
        }
        let target = segment_pos.offset(side.to_offset());
        if let Some(direct) = belt::direct_input_at(world, &target) {
            let one = current.stack.copy_with_count(1);
            let rem = belt::handle_insertion_stack(&direct, world, &one, side, false);
            if rem.is_empty() {
                current.stack.decrement(1);
                tunnel.flap(side, false);
            }
        }
    }
    false
}

/// `BeltTunnelBlock.updateTunnel`: recomputes shape and flap/side lists when
/// a side belt or neighbor below changes.
pub(in crate::mods::create) fn refresh_at(world: &Arc<World>, pos: &BlockPos) {
    let (block, state) = world.get_block_and_state(pos);
    if !is_tunnel(block) {
        return;
    }
    let axis = tunnel_axis(state.id);
    let cur_shape = mods::state_prop(state.id, "shape").unwrap_or("straight");
    let new_shape = compute_tunnel_shape(world, pos, axis);
    if !(cur_shape == "closed" && new_shape == "window") {
        let updated = set_props(block, state.id, &[("shape", new_shape)]);
        if updated != state.id {
            world.set_block_state(pos, updated, BlockFlags::NOTIFY_ALL);
        }
    }
    if let Some(tunnel) = tunnel_at(world, pos) {
        tunnel.update_connections(world);
    }
}

/// Create's `BeltTunnelBlock` & `BrassTunnelBlock` (`create:andesite_tunnel`, `create:brass_tunnel`).
pub struct TunnelBlock<const BRASS: bool>;

impl<const BRASS: bool> BlockMetadata for TunnelBlock<BRASS> {
    fn ids() -> Box<[BlockId]> {
        let name = if BRASS { BRASS_TUNNEL } else { ANDESITE_TUNNEL };
        crate::mods::ported_blocks("create", &[name])
    }
}

impl<const BRASS: bool> BlockBehaviour for TunnelBlock<BRASS> {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        let Some(world) = args.world else {
            return true;
        };
        let below = args.position.down();
        let (b, s) = world.get_block_and_state(&below);
        b.name == "create:belt" && mods::state_prop(s.id, "slope") == Some("horizontal")
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let below = args.position.down();
        let below_state = args.world.get_block_state_id(&below);
        let axis = crate::mods::create::decoration::facing_of(below_state)
            .map_or(Axis::Z, |f| f.to_axis());
        let axis_str = if axis == Axis::X { "x" } else { "z" };
        set_props(
            args.block,
            args.block.default_state.id,
            &[("axis", axis_str), ("shape", "straight")],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        // Auto-case uncased belt below (Create's `BeltTunnelItem`).
        let below = args.position.down();
        if args.world.get_block(&below).name == "create:belt" {
            belt::set_casing_at(args.world, &below, BRASS);
        }
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(TunnelBlockEntity::new(*args.position, BRASS)));
        }
        let state = args.world.get_block_state_id(args.position);
        let axis = tunnel_axis(state);
        let shape = compute_tunnel_shape(args.world, args.position, axis);
        let updated = set_props(args.block, state, &[("shape", shape)]);
        if updated != state {
            args.world
                .set_block_state(args.position, updated, BlockFlags::NOTIFY_ALL);
        }
        if let Some(tunnel) = tunnel_at(args.world, args.position) {
            tunnel.update_connections(args.world);
        }
        // Refresh laterally adjacent tunnels.
        let (_, _, left, right) = axis_directions(axis);
        for side in [left, right] {
            let adj = args.position.offset(side.to_offset());
            if let Some(other) = tunnel_at(args.world, &adj) {
                other.update_connections(args.world);
            }
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let axis = tunnel_axis(args.state_id);
        let cur_shape = mods::state_prop(args.state_id, "shape").unwrap_or("straight");
        let new_shape = compute_tunnel_shape(args.world, args.position, axis);
        if cur_shape == "closed" && new_shape == "window" {
            return args.state_id;
        }
        set_props(args.block, args.state_id, &[("shape", new_shape)])
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        let new_block = Block::from_state_id(args.world.get_block_state_id(args.position));
        if new_block.id != args.block.id {
            if let Some(tunnel) = tunnel_at(args.world, args.position) {
                tunnel.drop_all(args.world);
            }
            let axis = tunnel_axis(args.old_state_id);
            let (_, _, left, right) = axis_directions(axis);
            for side in [left, right] {
                let adj = args.position.offset(side.to_offset());
                if let Some(other) = tunnel_at(args.world, &adj) {
                    other.update_connections(args.world);
                }
            }
        }
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if !BRASS || args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(tunnel) = tunnel_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let group = tunnel.connected_brass_group(args.world);
        let mut took_any = false;
        for member in group {
            let stack = {
                let mut d = member
                    .data
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                std::mem::replace(&mut d.stack_to_distribute, ItemStack::EMPTY.clone())
            };
            if !stack.is_empty() {
                took_any = true;
                let mut give = stack;
                if !args.player.inventory.insert_stack_anywhere(&mut give) && !give.is_empty() {
                    args.world.drop_stack_at(
                        member.position.to_centered_f64(),
                        Vector3::default(),
                        give,
                    );
                }
                member.sync(args.world);
            }
        }
        if took_any {
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            if args.player.get_entity().is_sneaking() {
                return wrench::use_on(&args);
            }
            let state = args.world.get_block_state_id(args.position);
            let shape = mods::state_prop(state, "shape").unwrap_or("straight");
            let next_shape = match shape {
                "window" => Some("closed"),
                "closed" => Some("window"),
                _ => None,
            };
            if let Some(ns) = next_shape {
                let updated = set_props(args.block, state, &[("shape", ns)]);
                args.world
                    .set_block_state(args.position, updated, BlockFlags::NOTIFY_ALL);
                return BlockActionResult::Success;
            }
            return BlockActionResult::Pass;
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        if !BRASS {
            return;
        }
        let Some(tunnel) = tunnel_at(args.world, args.position) else {
            return;
        };
        if args.behaviour == 0 {
            let mode = SelectionMode::from_index(args.settings.value);
            for member in tunnel.connected_brass_group(args.world) {
                member
                    .data
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .mode = mode;
                member.sync(args.world);
            }
            feedback_sound(args.world, args.position);
        } else if let Some(filter) = tunnel.filter_for(args.side) {
            filter.set_value_settings(args.world, args.position, args.settings);
            tunnel.sync(args.world);
            feedback_sound(args.world, args.position);
        }
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        if !BRASS {
            return BlockActionResult::Pass;
        }
        let Some(tunnel) = tunnel_at(args.world, args.position) else {
            return BlockActionResult::Pass;
        };
        let Some(filter) = tunnel.filter_for(args.side) else {
            return BlockActionResult::Pass;
        };
        if filter.on_short_interact(args.world, args.position, args.player, args.hand) {
            tunnel.sync(args.world);
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}
