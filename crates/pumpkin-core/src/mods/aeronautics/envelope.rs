//! Aeronautics' balloon skin: the sixteen envelopes, and the envelopes a
//! shaft runs through.
//!
//! Ported from `A:content.blocks.hot_air.envelope` (Create: Aeronautics
//! for 1.21.1, MIT licensed), on Create's `EncasedShaftBlock`.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnLandedUponArgs, OnPlaceArgs, PlacedArgs,
    UpdateEntityMovementAfterFallOnArgs, UseWithItemArgs, bounce_entity_after_fall,
    stop_vertical_movement_after_fall,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics;
use crate::mods::create::wrench;
use crate::world::World;

/// The sixteen colours, in `DyeColor`'s order.
pub(crate) const COLOURS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

/// `AeroBlocks.DYED_ENVELOPE_BLOCKS`.
const ENVELOPES: [&str; 16] = [
    "aeronautics:white_envelope",
    "aeronautics:orange_envelope",
    "aeronautics:magenta_envelope",
    "aeronautics:light_blue_envelope",
    "aeronautics:yellow_envelope",
    "aeronautics:lime_envelope",
    "aeronautics:pink_envelope",
    "aeronautics:gray_envelope",
    "aeronautics:light_gray_envelope",
    "aeronautics:cyan_envelope",
    "aeronautics:purple_envelope",
    "aeronautics:blue_envelope",
    "aeronautics:brown_envelope",
    "aeronautics:green_envelope",
    "aeronautics:red_envelope",
    "aeronautics:black_envelope",
];

/// The block entity type of `AeroBlocks.ENVELOPE_ENCASED_SHAFTS`, one for all
/// their colours.
pub const ENCASED_SHAFT_ENTITY: &str = "aeronautics:envelope_encased_shaft";

/// `AeroBlocks.ENVELOPE_ENCASED_SHAFTS`.
const ENCASED_SHAFTS: [&str; 16] = [
    "aeronautics:white_envelope_encased_shaft",
    "aeronautics:orange_envelope_encased_shaft",
    "aeronautics:magenta_envelope_encased_shaft",
    "aeronautics:light_blue_envelope_encased_shaft",
    "aeronautics:yellow_envelope_encased_shaft",
    "aeronautics:lime_envelope_encased_shaft",
    "aeronautics:pink_envelope_encased_shaft",
    "aeronautics:gray_envelope_encased_shaft",
    "aeronautics:light_gray_envelope_encased_shaft",
    "aeronautics:cyan_envelope_encased_shaft",
    "aeronautics:purple_envelope_encased_shaft",
    "aeronautics:blue_envelope_encased_shaft",
    "aeronautics:brown_envelope_encased_shaft",
    "aeronautics:green_envelope_encased_shaft",
    "aeronautics:red_envelope_encased_shaft",
    "aeronautics:black_envelope_encased_shaft",
];

/// The colour `colour`'s place among the sixteen.
fn index_of(colour: &str) -> Option<usize> {
    COLOURS.iter().position(|known| *known == colour)
}

/// The colour of the envelope block `name`, and whether a shaft runs
/// through it; `None` for any other block.
#[must_use]
pub fn colour_of(name: &str) -> Option<(&'static str, bool)> {
    let path = name.strip_prefix("aeronautics:")?;
    if let Some(colour) = path.strip_suffix("_envelope_encased_shaft") {
        return index_of(colour).map(|index| (COLOURS[index], true));
    }
    let colour = path.strip_suffix("_envelope")?;
    index_of(colour).map(|index| (COLOURS[index], false))
}

/// Whether `name` is one of the sixteen envelope-encased shafts.
#[must_use]
pub fn is_encased_shaft(name: &str) -> bool {
    colour_of(name).is_some_and(|(_, encased)| encased)
}

/// `SimItemService.getDyeColor` for the dyes of the pack: the colour of the
/// dye `stack` holds, if it is one.
pub(crate) fn dye_colour(stack: &ItemStack) -> Option<&'static str> {
    let path = stack
        .item
        .registry_key
        .strip_prefix("minecraft:")
        .unwrap_or(stack.item.registry_key);
    let colour = path.strip_suffix("_dye")?;
    index_of(colour).map(|index| COLOURS[index])
}

/// `EncasingRegistry` as Aeronautics extends it: the envelope `stack` is
/// encases the shaft `block` into an envelope-encased shaft of its colour.
#[must_use]
pub fn encases(stack: &ItemStack, block: &str) -> Option<&'static str> {
    if block != "create:shaft" {
        return None;
    }
    let (colour, encased) = colour_of(stack.item.registry_key)?;
    if encased {
        return None;
    }
    Some(ENCASED_SHAFTS[index_of(colour)?])
}

/// Aeronautics' `EnvelopeBlock`: a full cube of airtight, light fabric.
pub struct EnvelopeBlock;

impl BlockMetadata for EnvelopeBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("aeronautics", &ENVELOPES)
    }
}

impl BlockBehaviour for EnvelopeBlock {
    /// `fallOn`: whatever lands on it takes no fall damage, unless it
    /// sneaks.
    fn on_landed_upon(&self, args: OnLandedUponArgs<'_>) {
        fall_on(&args, 0.0);
    }

    /// `updateEntityAfterFallOn`: it bounces back at 65 % of its speed.
    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        if args.entity.get_entity().is_sneaking() {
            stop_vertical_movement_after_fall(args.entity);
        } else {
            bounce_entity_after_fall(args.entity, 0.65);
        }
    }

    /// `useItemOn` with a dye.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        dye(&args)
    }
}

/// Aeronautics' `EnvelopeEncasedShaftBlock`: Create's encased shaft in an
/// envelope, a kinetic block along its axis.
pub struct EnvelopeEncasedShaftBlock;

impl BlockMetadata for EnvelopeEncasedShaftBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("aeronautics", &ENCASED_SHAFTS)
    }
}

impl BlockBehaviour for EnvelopeEncasedShaftBlock {
    /// `RotatedPillarKineticBlock.getStateForPlacement`, as a shaft's.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        kinetics::blocks::shaft_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn` with a dye, then `EncasedShaftBlock`'s wrench: turned,
    /// or sneaking, its casing taken off for the shaft.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if dye_colour(args.item_stack).is_some() {
            return dye(&args);
        }
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        if args.player.get_entity().is_sneaking() {
            let result = kinetics::relays::unwrap_wrenched(&args);
            // `onSneakWrenched`: the envelope goes back to the player.
            if matches!(result, BlockActionResult::SuccessServer)
                && args.player.gamemode.load() != GameMode::Creative
                && let Some(item) = pumpkin_data::item::Item::from_registry_key(ENVELOPES[0])
            {
                let mut stack = ItemStack::new(1, item);
                if !args.player.inventory.insert_stack_anywhere(&mut stack) && !stack.is_empty() {
                    args.world.drop_stack(args.position, stack);
                }
            }
            return result;
        }
        wrench::use_on(&args)
    }

    /// `fallOn`: half the fall damage, none when sneaking.
    fn on_landed_upon(&self, args: OnLandedUponArgs<'_>) {
        fall_on(&args, 0.5);
    }

    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        if args.entity.get_entity().is_sneaking() {
            stop_vertical_movement_after_fall(args.entity);
            return;
        }
        // `bounceUp`: the living bounce half way, the rest a quarter.
        let entity = args.entity.get_entity();
        let factor = if args.entity.get_living_entity().is_some() {
            0.5
        } else {
            0.25
        };
        let mut velocity = entity.velocity.load();
        if velocity.y < 0.0 {
            velocity.y = -velocity.y * factor;
            entity.velocity.store(velocity);
        }
    }
}

/// `Block.fallOn` as the envelopes have it: sneaking takes the fall as any
/// block gives it, otherwise at `multiplier` of the damage.
fn fall_on(args: &OnLandedUponArgs<'_>, multiplier: f32) {
    let Some(living) = args.entity.get_living_entity() else {
        return;
    };
    if args.entity.get_entity().is_sneaking() {
        living.handle_fall_damage(args.entity, args.fall_distance, 1.0);
    } else {
        living.handle_fall_damage(args.entity, args.fall_distance, multiplier);
    }
}

/// `useItemOn` with a dye: the dye is heard, then it spreads.
fn dye(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    let Some(colour) = dye_colour(args.item_stack) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    args.world.play_sound_fine(
        Sound::ItemDyeUse,
        SoundCategory::Blocks,
        &args.position.to_centered_f64(),
        1.0,
        1.1 - rand::random::<f32>() * 0.2,
    );
    apply_dye(args.world, args.position, colour);
    BlockActionResult::SuccessServer
}

/// `EnvelopeBlock.applyDye`: the envelope the dye is used on takes the
/// colour; if it has it already, the envelopes next to it that have it not;
/// and if there are none, every envelope connected to it, through faces and
/// edges, as far as 126 steps reach.
fn apply_dye(world: &Arc<World>, position: &BlockPos, colour: &'static str) {
    if self_dye(world, position, colour) {
        return;
    }
    let mut has_dyed = false;
    for direction in BlockDirection::all() {
        has_dyed |= self_dye(world, &position.offset(direction.to_offset()), colour);
    }
    if has_dyed {
        return;
    }
    let Some(index) = index_of(colour) else {
        return;
    };
    let mut frontier = VecDeque::from([*position]);
    let mut visited = HashSet::from([*position]);
    let mut timeout = 125.0f32;
    while let Some(current) = frontier.pop_front() {
        if timeout < 0.0 {
            break;
        }
        timeout -= 1.0;
        for offset in CONNECTING_OFFSETS {
            let next = current.offset(Vector3::new(offset[0], offset[1], offset[2]));
            if visited.contains(&next) {
                continue;
            }
            let (block, state) = world.get_block_and_state(&next);
            let dyed = multi_dye(world, &next, block, state.id, index, false)
                || multi_dye(world, &next, block, state.id, index, true);
            if !dyed {
                continue;
            }
            frontier.push_back(next);
            visited.insert(next);
        }
    }
}

/// `EnvelopeBlock.DIRECTION_OFFSETS`: the six faces and the twelve edges.
const CONNECTING_OFFSETS: [[i32; 3]; 18] = [
    [1, 0, 0],
    [-1, 0, 0],
    [0, 1, 0],
    [0, -1, 0],
    [0, 0, 1],
    [0, 0, -1],
    [1, 1, 0],
    [-1, -1, 0],
    [1, -1, 0],
    [-1, 1, 0],
    [1, 0, 1],
    [-1, 0, -1],
    [1, 0, -1],
    [-1, 0, 1],
    [0, 1, 1],
    [0, -1, -1],
    [0, -1, 1],
    [0, 1, -1],
];

/// `selfDye`: the envelope at `position` takes `colour` if it is one of
/// another colour; whether it did.
fn self_dye(world: &Arc<World>, position: &BlockPos, colour: &str) -> bool {
    let (block, state) = world.get_block_and_state(position);
    let Some((current, encased)) = colour_of(block.name) else {
        return false;
    };
    if current == colour {
        return false;
    }
    let Some(index) = index_of(colour) else {
        return false;
    };
    let target = if encased {
        Block::from_registry_key(ENCASED_SHAFTS[index])
            .map_or(state.id, |target| with_axis(target, state.id))
    } else {
        Block::from_registry_key(ENVELOPES[index]).map_or(state.id, |next| next.default_state.id)
    };
    world.set_block_state(position, target, BlockFlags::NOTIFY_ALL);
    true
}

/// `multiDye`: the envelope at `position` of the kind `encased` becomes
/// `new_state`, its axis kept; whether it is one of that kind at all.
fn multi_dye(
    world: &Arc<World>,
    position: &BlockPos,
    block: &Block,
    state: BlockStateId,
    colour: usize,
    encased: bool,
) -> bool {
    if colour_of(block.name).map(|(_, shaft)| shaft) != Some(encased) {
        return false;
    }
    let target = if encased {
        Block::from_registry_key(ENCASED_SHAFTS[colour]).map(|target| with_axis(target, state))
    } else {
        Block::from_registry_key(ENVELOPES[colour]).map(|next| next.default_state.id)
    };
    match target {
        Some(target) if target != state => {
            world.set_block_state(position, target, BlockFlags::NOTIFY_ALL);
            true
        }
        Some(_) => true,
        None => false,
    }
}

/// `BlockHelper.copyProperties`: the encased shaft's `axis`.
fn with_axis(block: &Block, state: BlockStateId) -> BlockStateId {
    let Some(axis) = mods::state_prop(state, "axis") else {
        return block.default_state.id;
    };
    let props: Vec<(&str, &str)> = mods::state_props(block.default_state.id)
        .iter()
        .map(|(key, value)| (*key, if *key == "axis" { axis } else { *value }))
        .collect();
    mods::state_with(block, &props).map_or(block.default_state.id, |next| next.id)
}
