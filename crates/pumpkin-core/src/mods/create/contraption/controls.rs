//! Create's contraption controls: toggle specific actor types (or all actors)
//! on a contraption by clicking the panel or via redstone when stationary.
//!
//! Ported from `com.simibubi.create.content.contraptions.actors.contraptionControls`
//! (`ContraptionControlsBlock`, `ContraptionControlsBlockEntity`,
//! `ContraptionControlsMovement`, `ContraptionControlsMovingInteraction`,
//! `ContraptionDisableActorPacket`) (Create 6.0.10, MIT licensed).

use std::any::Any;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockId, BlockStateId, HorizontalFacingExt, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::version::JavaMinecraftVersion;

use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, NormalUseArgs, OnNeighborUpdateArgs, OnPlaceArgs,
    OnShortInteractArgs, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::decoration::{bool_str, direction_name, set_props};
use crate::mods::create::logistics::filter::FilteringBehaviour;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::world::World;

/// `AllBlocks.CONTRAPTION_CONTROLS` / `AllBlockEntityTypes.CONTRAPTION_CONTROLS`.
pub const CONTRAPTION_CONTROLS: &str = "create:contraption_controls";
/// `AllPackets.CONTRAPTION_ACTOR_TOGGLE`.
pub const CONTRAPTION_ACTOR_TOGGLE: &str = "create:contraption_actor_toggle";

/// `ContraptionControlsBlockEntity`: holds `Disabled`, `Powered` and an actor
/// filter (`create:contraption_controlled`).
pub struct ContraptionControlsBlockEntity {
    position: BlockPos,
    disabled: AtomicBool,
    powered: AtomicBool,
    filtering: FilteringBehaviour,
}

impl ContraptionControlsBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            disabled: AtomicBool::new(false),
            powered: AtomicBool::new(false),
            filtering: FilteringBehaviour::new(),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let controls = Self::new(position);
        controls
            .disabled
            .store(nbt.get_bool("Disabled").unwrap_or(false), Ordering::Relaxed);
        controls
            .powered
            .store(nbt.get_bool("Powered").unwrap_or(false), Ordering::Relaxed);
        controls.filtering.read_nbt(nbt);
        controls
    }

    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Relaxed)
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

    /// `ContraptionControlsBlockEntity.updatePoweredState`: edge-triggered
    /// redstone sets both `powered` and `disabled` to the new signal state.
    fn update_powered(&self, world: &Arc<World>) {
        let signal = block_receives_redstone_power(world, &self.position);
        if self.powered.swap(signal, Ordering::Relaxed) != signal {
            self.disabled.store(signal, Ordering::Relaxed);
            self.sync(world);
        }
    }
}

impl BlockEntity for ContraptionControlsBlockEntity {
    fn resource_location(&self) -> &'static str {
        CONTRAPTION_CONTROLS
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Disabled", self.disabled.load(Ordering::Relaxed));
        nbt.put_bool("Powered", self.powered.load(Ordering::Relaxed));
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

/// Whether `stack` is allowed in a contraption controls filter slot
/// (`AllItemTags.CONTRAPTION_CONTROLLED` or empty).
#[must_use]
pub fn is_valid_filter(stack: &ItemStack) -> bool {
    stack.is_empty() || mods::item_has_tag(stack.item, "create:contraption_controlled")
}

/// Broadcasts `ContraptionDisableActorPacket` (`create:contraption_actor_toggle`)
/// to players tracking `entity_id`.
pub(super) fn send_actor_toggle(world: &World, entity_id: i32, filter: &ItemStack, enable: bool) {
    let mut buf = Vec::with_capacity(32);
    if buf.write_i32(entity_id).is_err() {
        return;
    }
    if ItemStackSerializer(Cow::Borrowed(filter))
        .write_with_version(&mut buf, &JavaMinecraftVersion::V_1_21)
        .is_err()
    {
        return;
    }
    if buf.write_bool(enable).is_err() {
        return;
    }
    let packet = CCustomPayload::new(CONTRAPTION_ACTOR_TOGGLE, &buf);
    if let Some(tracked) = world.entity_tracker.get_tracked_entity(entity_id) {
        tracked.send_to_tracking_players(&packet, world);
    }
}

fn with_controls<R>(
    world: &Arc<World>,
    pos: &BlockPos,
    f: impl FnOnce(&ContraptionControlsBlockEntity) -> R,
) -> Option<R> {
    let be = world.get_block_entity(pos)?;
    be.as_any()
        .downcast_ref::<ContraptionControlsBlockEntity>()
        .map(f)
}

/// Create's `ContraptionControlsBlock` (`create:contraption_controls`).
pub struct ContraptionControlsBlock;

impl BlockMetadata for ContraptionControlsBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[CONTRAPTION_CONTROLS])
    }
}

impl BlockBehaviour for ContraptionControlsBlock {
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
                ("open", "false"),
                ("virtual", "false"),
                ("waterlogged", bool_str(args.replacing.water_source())),
            ],
        )
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            args.world
                .add_block_entity(Arc::new(ContraptionControlsBlockEntity::new(
                    *args.position,
                )));
        }
        with_controls(args.world, args.position, |c| c.update_powered(args.world));
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        with_controls(args.world, args.position, |c| c.update_powered(args.world));
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if args.player.get_entity().is_sneaking() {
            return BlockActionResult::Pass;
        }
        let Some(disabled) = with_controls(args.world, args.position, |c| {
            let next = !c.disabled.load(Ordering::Relaxed);
            c.disabled.store(next, Ordering::Relaxed);
            c.sync(args.world);
            next
        }) else {
            return BlockActionResult::Pass;
        };
        play_named_sound(
            args.world,
            "create:controller_click",
            SoundCategory::Blocks,
            &args.position.to_centered_f64(),
            1.0,
            if disabled { 0.8 } else { 1.5 },
            None,
        );
        BlockActionResult::Success
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_short_interact(&self, args: OnShortInteractArgs<'_>) -> BlockActionResult {
        let held = args.player.inventory().get_stack_in_hand(args.hand);
        if !is_valid_filter(&held) {
            return BlockActionResult::Pass;
        }
        let changed = with_controls(args.world, args.position, |c| {
            let changed =
                c.filtering
                    .on_short_interact(args.world, args.position, args.player, args.hand);
            if changed {
                c.sync(args.world);
            }
            changed
        })
        .unwrap_or(false);
        let _ = Block::AIR;
        if changed {
            BlockActionResult::Success
        } else {
            BlockActionResult::Pass
        }
    }
}

/// Whether two actor control filters match (`Contraption.isSameFilter`).
#[must_use]
pub(super) const fn same_filter(a: &ItemStack, b: &ItemStack) -> bool {
    (a.is_empty() && b.is_empty()) || (!a.is_empty() && !b.is_empty() && a.item.id == b.item.id)
}

/// Applies a moving `ContraptionControlsMovingInteraction.handlePlayerInteraction`
/// click on `filter`, updating `disabled_actors` and returning `(changed_filters, enable)`
/// pairs to apply to actors and broadcast via `send_actor_toggle`.
pub(super) fn toggle_moving_filter(
    disabled_actors: &mut Vec<ItemStack>,
    all_actor_items: &[ItemStack],
    filter: &ItemStack,
) -> Vec<(ItemStack, bool)> {
    let mut disable = true;
    let mut invert = false;
    let mut idx = 0;
    while idx < disabled_actors.len() {
        let entry = &disabled_actors[idx];
        if entry.is_empty() {
            disabled_actors.remove(idx);
            disable = false;
            if !filter.is_empty() {
                invert = true;
            }
            continue;
        }
        if same_filter(entry, filter) {
            disabled_actors.remove(idx);
            disable = false;
            continue;
        }
        idx += 1;
    }

    let mut updates = Vec::new();
    if invert {
        // Switching from "all disabled" to enabling only `filter`: disable all other actor types.
        for item in all_actor_items {
            if !item.is_empty()
                && !same_filter(item, filter)
                && !disabled_actors.iter().any(|d| same_filter(d, item))
            {
                disabled_actors.push(item.clone());
                updates.push((item.clone(), false));
            }
        }
        updates.push((filter.clone(), true));
        return updates;
    }

    if filter.is_empty() {
        disabled_actors.clear();
    }
    if disable {
        disabled_actors.push(filter.clone());
    }
    updates.push((filter.clone(), !disable));
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::item::Item;

    #[test]
    fn toggle_moving_filter_handles_all_specific_and_invert() {
        let drill = ItemStack::new(1, &Item::IRON_PICKAXE);
        let saw = ItemStack::new(1, &Item::IRON_AXE);
        let all = ItemStack::EMPTY.clone();
        let all_actors = vec![drill.clone(), saw.clone()];
        let mut disabled = Vec::new();

        // Disable all actors.
        let u1 = toggle_moving_filter(&mut disabled, &all_actors, &all);
        assert_eq!(u1.len(), 1);
        assert!(!u1[0].1);
        assert_eq!(disabled.len(), 1);
        assert!(disabled[0].is_empty());

        // Toggle drill while all are disabled -> inverts: disables saw, enables drill.
        let u2 = toggle_moving_filter(&mut disabled, &all_actors, &drill);
        assert!(u2.iter().any(|(s, en)| s.item.id == saw.item.id && !*en));
        assert!(u2.iter().any(|(s, en)| s.item.id == drill.item.id && *en));
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0].item.id, saw.item.id);

        // Toggle saw again -> re-enables saw, disabled becomes empty.
        let u3 = toggle_moving_filter(&mut disabled, &all_actors, &saw);
        assert_eq!(u3.len(), 1);
        assert!(u3[0].1);
        assert!(disabled.is_empty());
    }
}
