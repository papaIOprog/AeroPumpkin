//! Simulated's directional gearshift: a shaft whose far half turns with the
//! source, against it, or stands still, by which of its two sides redstone
//! powers.
//!
//! Ported from `S:content.blocks.directional_gearshift` (Create: Aeronautics'
//! Simulated, MIT licensed). The relay itself is Create's
//! `SplitShaftBlockEntity`, in `crate::mods::create::kinetics`.

use pumpkin_data::BlockDirection;
use pumpkin_data::block_properties::Axis;

use pumpkin_data::{Block, BlockId, BlockStateId, FacingExt, HorizontalFacingExt, mods};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::redstone::get_redstone_power;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs,
    PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, facing};
use crate::world::World;

/// The gearshift's block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:directional_gearshift";

/// Simulated's `DirectionalGearshiftBlock`, a `DirectionalAxisKineticBlock`.
pub struct DirectionalGearshiftBlock;

impl BlockMetadata for DirectionalGearshiftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[ENTITY])
    }
}

/// `getLeftDirection`: the dark, powerable side is the way it faces; the
/// other side is across.
fn left(state: BlockStateId) -> BlockDirection {
    facing(state).unwrap_or(BlockDirection::North)
}

impl DirectionalGearshiftBlock {
    /// `getPoweredState`: each side's flag follows the redstone signal that
    /// reaches the gearshift from it.
    fn powered_state(world: &World, mut state: BlockStateId, position: &BlockPos) -> BlockStateId {
        let block = Block::from_state_id(state);
        for (name, side) in [
            ("left_powered", left(state)),
            ("right_powered", left(state).opposite()),
        ] {
            let at = position.offset(side.to_offset());
            let (source, source_state) = world.get_block_and_state(&at);
            let powered = get_redstone_power(source, source_state, world, &at, side) > 0;
            let was = mods::state_prop(state, name) == Some("true");
            if was != powered
                && let Some(next) = crate::mods::simulated::directional_axis::with(
                    block,
                    state,
                    name,
                    bool_str(powered),
                )
            {
                state = next;
            }
        }
        state
    }
}

const fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

impl BlockBehaviour for DirectionalGearshiftBlock {
    /// `getStateForPlacement`: the dark side is the way the player looks
    /// beside a shaft, else across from it; the bar lies where the shafts
    /// around it are, or across the look.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let entity = args.player.get_entity();
        let looking = entity.get_facing().to_block_direction();
        let sneaking = entity.is_sneaking();
        let preferred = kinetics::blocks::preferred_axis(args.world, args.position)
            .filter(|axis| *axis != looking.to_axis() && !sneaking);
        let (mut dark, along_first) = match preferred {
            Some(preferred) => (
                looking,
                preferred == Axis::X || (preferred == Axis::Y && looking.to_axis() == Axis::X),
            ),
            None if looking.is_horizontal() => (
                looking.rotate_counter_clockwise(),
                looking.to_axis() == Axis::X,
            ),
            None => {
                let horizontal = entity.get_horizontal_facing().to_block_direction();
                (
                    horizontal.rotate_counter_clockwise(),
                    horizontal.to_axis() == Axis::Z,
                )
            }
        };
        if sneaking {
            dark = dark.opposite();
        }
        let state = mods::state_with(
            args.block,
            &[
                ("facing", direction_name(dark)),
                (
                    "axis_along_first",
                    if along_first { "true" } else { "false" },
                ),
            ],
        )
        .map_or(args.block.default_state.id, |state| state.id);
        Self::powered_state(args.world, state, args.position)
    }

    /// `neighborChanged`: a side's power changed, so the block detaches from
    /// its network, takes the new state and looks for what turns it a tick on.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let next = Self::powered_state(args.world, state, args.position);
        if next == state {
            return;
        }
        kinetics::detach_for_a_moment(args.world, args.position, args.block, true);
        args.world
            .set_block_state(args.position, next, BlockFlags::NOTIFY_LISTENERS);
    }

    /// `tick`: `RotationPropagator.handleAdded`.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        kinetics::attach(args.world, args.position);
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `onWrenched`: turned like any directional block, and detached so the
    /// turned block joins its network anew.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let result = wrench::use_on(&args);
        if result.consumes_action() {
            kinetics::detach_for_a_moment(args.world, args.position, args.block, true);
        }
        result
    }
}
