//! Create's mechanical roller: a contraption actor that crushes obstacles in a
//! 3-block tunnel and paves or fills terrain beneath it from contraption storage.
//!
//! Ported from `com.simibubi.create.content.contraptions.actors.roller`
//! (`RollerBlock`, `RollerBlockEntity`, `RollerMovementBehaviour`)
//! (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::Axis;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, OnShortInteractArgs, PlacedArgs,
    SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, set_props};
use crate::mods::create::logistics::filter::FilteringBehaviour;
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::world::World;

/// `AllBlocks.MECHANICAL_ROLLER` / `AllBlockEntityTypes.MECHANICAL_ROLLER`.
pub const MECHANICAL_ROLLER: &str = "create:mechanical_roller";

/// `CKinetics.rollerFillDepth` default (12 blocks).
pub(super) const ROLLER_FILL_DEPTH: i32 = 12;

/// `RollerBlockEntity.RollingMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RollingMode {
    /// `TUNNEL_PAVE` (0): clears a 3-block tunnel above and paves the floor.
    #[default]
    TunnelPave,
    /// `STRAIGHT_FILL` (1): fills straight down beneath the roller.
    StraightFill,
    /// `WIDE_FILL` (2): fills a diamond-widening embankment beneath the roller.
    WideFill,
}

impl RollingMode {
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::StraightFill,
            2 => Self::WideFill,
            _ => Self::TunnelPave,
        }
    }

    #[must_use]
    pub const fn index(self) -> i32 {
        match self {
            Self::TunnelPave => 0,
            Self::StraightFill => 1,
            Self::WideFill => 2,
        }
    }
}

/// Create's `RollerBlockEntity`: stores rolling mode (`ScrollValue`) and pave
/// block material (`Filter`), sharing changes across laterally adjacent rollers.
pub struct RollerBlockEntity {
    position: BlockPos,
    mode: Mutex<RollingMode>,
    filtering: FilteringBehaviour,
}

impl RollerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            mode: Mutex::new(RollingMode::TunnelPave),
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let roller = Self::new(position);
        *roller
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            RollingMode::from_index(nbt.get_int("ScrollValue").unwrap_or(0));
        roller.filtering.read_nbt(nbt);
        roller
    }

    #[must_use]
    pub fn mode(&self) -> RollingMode {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[must_use]
    pub fn filter(&self) -> ItemStack {
        self.filtering.filter()
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(be) = world.get_block_entity(&self.position) {
            world.update_block_entity(&be);
        }
    }

    /// `RollerBlockEntity.searchForSharedValues`: copies `(mode, filter)` from
    /// an adjacent matching roller on placement.
    fn search_for_shared_values(&self, world: &Arc<World>) {
        let my_state = world.get_block_state_id(&self.position);
        let Some(facing) = super::facing_of(my_state) else {
            return;
        };
        let lateral = facing.clockwise_around(Axis::Y);
        for dir in [lateral, lateral.opposite()] {
            let neighbor_pos = self.position.offset(dir.to_offset());
            if world.get_block_state_id(&neighbor_pos) != my_state {
                continue;
            }
            if let Some((mode, filter)) =
                with_roller(world, &neighbor_pos, |other| (other.mode(), other.filter()))
            {
                *self
                    .mode
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
                self.filtering.set_filter(filter);
                self.sync(world);
                return;
            }
        }
    }

    /// Propagates updated `(mode, filter)` to up to 99 contiguous matching
    /// rollers on each lateral side.
    fn share_values_laterally(&self, world: &Arc<World>) {
        let my_state = world.get_block_state_id(&self.position);
        let Some(facing) = super::facing_of(my_state) else {
            return;
        };
        let mode = self.mode();
        let filter = self.filter();
        let lateral = facing.clockwise_around(Axis::Y);
        for dir in [lateral, lateral.opposite()] {
            for dist in 1..100 {
                let pos = self.position.offset(dir.to_offset() * dist);
                if world.get_block_state_id(&pos) != my_state {
                    break;
                }
                with_roller(world, &pos, |other| {
                    *other
                        .mode
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
                    other.filtering.set_filter(filter.clone());
                    other.sync(world);
                });
            }
        }
    }
}

impl BlockEntity for RollerBlockEntity {
    fn resource_location(&self) -> &'static str {
        MECHANICAL_ROLLER
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("ScrollValue", self.mode().index());
        self.filtering.write_nbt(nbt);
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

/// Resolves the block state a roller places for a filter item (`RollerBlockEntity.isValidMaterial`
/// / `getStateToPaveWith`). Slabs promote to `type=double`; full solid blocks use
/// their default state.
#[must_use]
pub(super) fn pave_state_for(stack: &ItemStack) -> Option<BlockStateId> {
    if stack.is_empty() {
        return None;
    }
    let block = Block::from_name(stack.item.registry_key)
        .or_else(|| Block::from_registry_key(stack.item.registry_key))?;
    if block == &Block::AIR || block.name.ends_with("_stairs") {
        return None;
    }
    if block.default_state.block_entity_type != u16::MAX {
        return None;
    }
    // Slabs promote to double slab for full-cube paving.
    if block.name.ends_with("_slab")
        && let Some(props) = block.properties(block.default_state.id)
    {
        let mut pairs: Vec<(&str, &str)> = props.to_props().into_iter().collect();
        for (k, v) in &mut pairs {
            if *k == "type" {
                *v = "double";
            }
        }
        for state in block.states {
            if let Some(sp) = block.properties(state.id) {
                let sp = sp.to_props();
                if pairs
                    .iter()
                    .all(|(k, v)| sp.iter().any(|(sk, sv)| sk == k && sv == v))
                {
                    return Some(state.id);
                }
            }
        }
    }
    (block.default_state.is_full_cube()
        && block
            .default_state
            .get_block_collision_shapes()
            .next()
            .is_some())
    .then_some(block.default_state.id)
}

fn with_roller<R>(
    world: &Arc<World>,
    pos: &BlockPos,
    f: impl FnOnce(&RollerBlockEntity) -> R,
) -> Option<R> {
    let be = world.get_block_entity(pos)?;
    be.as_any().downcast_ref::<RollerBlockEntity>().map(f)
}

/// Create's `RollerBlock` (`create:mechanical_roller`).
pub struct RollerBlock;

impl BlockMetadata for RollerBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[MECHANICAL_ROLLER])
    }
}

impl BlockBehaviour for RollerBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing: BlockDirection = args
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
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(RollerBlockEntity::new(*args.position)));
        }
        with_roller(args.world, args.position, |r| {
            r.search_for_shared_values(args.world);
        });
    }

    /// `AttachedActorBlock.onWrenched` returns FAIL; sneaking wrench picks up.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) && args.player.get_entity().is_sneaking() {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        with_roller(args.world, args.position, |r| {
            *r.mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                RollingMode::from_index(args.settings.value);
            r.sync(args.world);
            r.share_values_laterally(args.world);
        });
        feedback_sound(args.world, args.position);
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        if !held.is_empty() && pave_state_for(&held).is_none() {
            return BlockActionResult::Pass;
        }
        let changed = with_roller(args.world, args.position, |r| {
            if r.filtering
                .on_short_interact(args.world, args.position, args.player, args.hand)
            {
                r.sync(args.world);
                r.share_values_laterally(args.world);
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
        if changed {
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}

/// `RollerMovementBehaviour.triggerPaver`: paves/fills beneath `anchor` using
/// `filter` material extracted from `storages`. Returns `true` if any block was
/// placed (so the roller stalls 2 ticks for settling / deeper layers).
pub(super) fn trigger_paver(
    world: &Arc<World>,
    anchor: BlockPos,
    mode: RollingMode,
    filter: &ItemStack,
    storages: &[Arc<super::entity::MountedInventory>],
) -> bool {
    let Some(pave_state) = pave_state_for(filter) else {
        return false;
    };
    let pave_block = Block::from_state_id(pave_state);
    let is_falling = matches!(
        pave_block.name,
        "sand" | "red_sand" | "gravel" | "soul_sand"
    ) || pave_block.name.ends_with("_concrete_powder");
    let max_depth = match mode {
        RollingMode::TunnelPave => 1,
        RollingMode::StraightFill | RollingMode::WideFill => ROLLER_FILL_DEPTH,
    };

    let mut any_placed = false;
    for y_off in 0..max_depth {
        let mut layer_placed = false;
        let radius = match mode {
            RollingMode::WideFill => (y_off + 1) / 2,
            RollingMode::TunnelPave | RollingMode::StraightFill => 0,
        };
        for dx in -radius..=radius {
            let max_dz = radius - dx.abs();
            for dz in -max_dz..=max_dz {
                let target = BlockPos::new(anchor.0.x + dx, anchor.0.y - y_off, anchor.0.z + dz);
                if try_fill(world, target, pave_state, filter, storages) {
                    layer_placed = true;
                    any_placed = true;
                }
            }
        }
        if layer_placed && !is_falling {
            break;
        }
    }
    any_placed
}

fn try_fill(
    world: &Arc<World>,
    pos: BlockPos,
    pave_state: BlockStateId,
    filter: &ItemStack,
    storages: &[Arc<super::entity::MountedInventory>],
) -> bool {
    if !world.is_in_build_limit(pos) || !world.level.is_chunk_loaded(&pos.chunk_position()) {
        return false;
    }
    let (existing_block, existing_state) = world.get_block_and_state(&pos);
    let pave_block = Block::from_state_id(pave_state);
    if existing_block.id == pave_block.id {
        return false;
    }
    if !existing_state.replaceable() && existing_state.get_block_collision_shapes().next().is_some()
    {
        return false;
    }
    if !super::entity::extract_one_matching(storages, filter) {
        return false;
    }
    world.set_block_state(
        &pos,
        pave_state,
        pumpkin_world::world::BlockFlags::NOTIFY_ALL,
    );
    true
}
