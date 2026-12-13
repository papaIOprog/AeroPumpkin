//! Create's `Contraption.searchMovedStructure` and `moveBlock`.
//!
//! These say which blocks a contraption of a bearing takes along, which
//! glue held them and which seats are among them. `C:` is
//! `com.simibubi.create.content.contraptions`.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use pumpkin_data::block_state::PistonBehavior;
use pumpkin_data::mods;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashSet;

use super::chassis;
use super::{facing_of, movement_necessary};
use crate::mods::create::kinetics::belt;
use crate::mods::glue::{GlueBox, glue_boxes};
use crate::world::World;
use crate::world::sublevel::attachment;

/// `CKinetics.maxBlocksMoved`: the most blocks a contraption may have.
pub const MAX_BLOCKS_MOVED: usize = 2048;
/// `CKinetics.maxRopeLength`: the most rope a pulley may let out.
const MAX_ROPE_LENGTH: i32 = 256;
/// `CKinetics.maxPistonPoles`: the most extension poles a mechanical piston may carry.
pub const MAX_PISTON_POLES: i32 = 64;

/// What a search found: the contraption's blocks, the glue entities that
/// held them together, and the seats among them, in world coordinates.
#[derive(Debug, Default)]
pub struct Gathered {
    pub blocks: Vec<Vector3<i32>>,
    pub glue: Vec<i32>,
    pub seats: Vec<Vector3<i32>>,
}

/// What `PistonContraption.assemble` gathered: the pre-collected poles/head
/// (already in retracted local coordinates) and the pushed/pulled structure.
pub struct PistonGathered {
    pub anchor: BlockPos,
    pub initial_length: i32,
    pub extension_length: i32,
    /// Pre-collected poles and head as `(local_pos, state_id)`.
    pub poles: Vec<(BlockPos, BlockStateId)>,
    pub gathered: Gathered,
}

/// Which world blocks belong to the contraption's controller and must not be
/// gathered (`Contraption.isAnchoringBlockAt`).
#[derive(Clone, Copy)]
enum Anchoring {
    Single(Vector3<i32>),
    Piston {
        piston_pos: Vector3<i32>,
        orientation: BlockDirection,
        extension_length: i32,
    },
    PulleyColumn {
        x: i32,
        z: i32,
        y_min: i32,
        y_max: i32,
    },
}

impl Anchoring {
    fn contains(self, at: Vector3<i32>) -> bool {
        match self {
            Self::Single(pos) => at == pos,
            Self::Piston {
                piston_pos,
                orientation,
                extension_length,
            } => {
                // `PistonContraption.isAnchoringBlockAt`: piston base and back poles.
                let diff = at - piston_pos;
                let step = orientation.opposite().to_offset();
                let along = diff.x * step.x + diff.y * step.y + diff.z * step.z;
                let on_line = diff == step * along;
                on_line && (0..=extension_length).contains(&along)
            }
            Self::PulleyColumn { x, z, y_min, y_max } => {
                at.x == x && at.z == z && (y_min..=y_max).contains(&at.y)
            }
        }
    }
}

/// `Contraption.searchMovedStructure` for a bearing.
///
/// The contraption is gathered from the block at `anchor`, in front of the
/// bearing, and never reaches `anchoring`, the bearing itself. `Err` carries
/// an `AssemblyException`'s message; `Ok(None)` is Create's `false`, a
/// contraption left unassembled without a message.
pub fn search(
    world: &Arc<World>,
    anchor: Vector3<i32>,
    anchoring: Vector3<i32>,
) -> Result<Option<Gathered>, String> {
    search_ignoring(world, anchor, anchoring, &FxHashSet::default())
}

/// The same, leaving the blocks in `ignore` where they are: a clockwork
/// bearing's minute hand does not take its hour hand's blocks
/// (`ClockworkContraption.moveBlock` over `ignoreBlocks`).
pub fn search_ignoring<H: std::hash::BuildHasher>(
    world: &Arc<World>,
    anchor: Vector3<i32>,
    anchoring: Vector3<i32>,
    ignore: &HashSet<Vector3<i32>, H>,
) -> Result<Option<Gathered>, String> {
    search_with_anchoring(world, anchor, Anchoring::Single(anchoring), ignore)
}

/// `PulleyContraption.assemble`: gathers the structure hanging under `anchor`,
/// excluding the rope column and pulley directly above it.
pub fn search_pulley(
    world: &Arc<World>,
    pulley_pos: BlockPos,
    initial_offset: i32,
) -> Result<Option<Gathered>, String> {
    let anchor = pulley_pos.down_height(initial_offset + 1);
    let anchoring = Anchoring::PulleyColumn {
        x: anchor.0.x,
        z: anchor.0.z,
        y_min: anchor.0.y + 1,
        y_max: anchor.0.y + initial_offset + 1,
    };
    search_with_anchoring(world, anchor.0, anchoring, &FxHashSet::default())
}

/// `GantryContraption.assemble`: gathers the carriage at `carriage_pos` and
/// everything attached to it, excluding the gantry shaft behind it.
pub fn search_gantry(
    world: &Arc<World>,
    carriage_pos: BlockPos,
    carriage_facing: BlockDirection,
) -> Result<Option<Gathered>, String> {
    let shaft_pos = carriage_pos.offset(carriage_facing.opposite().to_offset());
    search_with_anchoring(
        world,
        carriage_pos.0,
        Anchoring::Single(shaft_pos.0),
        &FxHashSet::default(),
    )
}

/// `MountedContraption.assemble`: gathers the structure above `assembler_pos`,
/// excluding the cart assembler itself.
pub fn search_mounted(
    world: &Arc<World>,
    assembler_pos: BlockPos,
) -> Result<Option<Gathered>, String> {
    search_with_anchoring(
        world,
        assembler_pos.up().0,
        Anchoring::Single(assembler_pos.0),
        &FxHashSet::default(),
    )
}

/// `PistonContraption.assemble`: collects front/back extension poles and head,
/// builds the pushing/pulling frontier, and gathers attached blocks.
#[expect(clippy::too_many_lines)]
pub fn search_piston(
    world: &Arc<World>,
    piston_pos: BlockPos,
    orientation: BlockDirection,
    retract: bool,
) -> Result<Option<PistonGathered>, String> {
    let (piston_block, piston_state) = world.get_block_and_state(&piston_pos);
    if !is_piston(piston_block) {
        return Ok(None);
    }
    let sticky = piston_block.name == "create:sticky_mechanical_piston";
    let extended = mods::state_prop(piston_state.id, "state") == Some("extended");
    let dir_name = crate::mods::create::decoration::direction_name(orientation);

    let Some(pole_block) = Block::from_registry_key("create:piston_extension_pole") else {
        return Ok(None);
    };
    let Some(head_block) = Block::from_registry_key("create:mechanical_piston_head") else {
        return Ok(None);
    };

    let mut raw_poles: Vec<(BlockPos, BlockStateId)> = Vec::new();
    let mut extensions_in_front = 0i32;

    if extended {
        let mut cursor = piston_pos;
        loop {
            let next_pos = cursor.offset(orientation.to_offset());
            let (next_block, next_state) = world.get_block_and_state(&next_pos);
            let is_aligned_pole = next_block.name == "create:piston_extension_pole"
                && facing_of(next_state.id).is_some_and(|f| f.to_axis() == orientation.to_axis());
            let is_matching_head = next_block.name == "create:mechanical_piston_head"
                && facing_of(next_state.id) == Some(orientation);
            if !is_aligned_pole && !is_matching_head {
                break;
            }
            cursor = next_pos;
            let oriented = crate::mods::create::decoration::set_props(
                next_block,
                next_state.id,
                &[("facing", dir_name)],
            );
            raw_poles.push((cursor, oriented));
            extensions_in_front += 1;
            if is_matching_head {
                break;
            }
            if extensions_in_front > MAX_PISTON_POLES {
                return Err("Too many piston extension poles".to_owned());
            }
        }
    }

    if extensions_in_front == 0 {
        let head_state = crate::mods::create::decoration::set_props(
            head_block,
            head_block.default_state.id,
            &[
                ("facing", dir_name),
                ("type", if sticky { "sticky" } else { "normal" }),
            ],
        );
        raw_poles.push((piston_pos, head_state));
    } else {
        let pole_state = crate::mods::create::decoration::set_props(
            pole_block,
            pole_block.default_state.id,
            &[("facing", dir_name)],
        );
        raw_poles.push((piston_pos, pole_state));
    }

    let mut extensions_in_back = 0i32;
    let mut back_cursor = piston_pos;
    loop {
        let next_pos = back_cursor.offset(orientation.opposite().to_offset());
        let (next_block, next_state) = world.get_block_and_state(&next_pos);
        let is_aligned_pole = next_block.name == "create:piston_extension_pole"
            && facing_of(next_state.id).is_some_and(|f| f.to_axis() == orientation.to_axis());
        if !is_aligned_pole {
            break;
        }
        back_cursor = next_pos;
        let oriented = crate::mods::create::decoration::set_props(
            next_block,
            next_state.id,
            &[("facing", dir_name)],
        );
        raw_poles.push((back_cursor, oriented));
        extensions_in_back += 1;
        if extensions_in_front + extensions_in_back > MAX_PISTON_POLES {
            return Err("Too many piston extension poles".to_owned());
        }
    }

    let extension_length = extensions_in_back + extensions_in_front;
    if extension_length == 0 {
        return Err("No piston extension poles found".to_owned());
    }

    let anchor = piston_pos.offset(orientation.to_offset());
    let poles = raw_poles
        .into_iter()
        .map(|(pole_pos, state_id)| {
            let shifted = pole_pos.offset(orientation.to_offset() * -extensions_in_front);
            (BlockPos(shifted.0 - anchor.0), state_id)
        })
        .collect();

    let mut search = Search {
        world,
        anchoring: Anchoring::Piston {
            piston_pos: piston_pos.0,
            orientation,
            extension_length,
        },
        glue: glue_boxes(world),
        frontier: VecDeque::new(),
        visited: FxHashSet::default(),
        ignore: FxHashSet::default(),
        gathered: Gathered::default(),
    };

    // `PistonContraption.addToInitialFrontier`.
    if !retract || sticky {
        let move_dir = if retract {
            orientation.opposite()
        } else {
            orientation
        };
        for offset in 0..=super::chassis::MAX_CHASSIS_RANGE {
            if offset == 1 && retract {
                break;
            }
            let current = anchor.offset(orientation.to_offset() * (offset + extensions_in_front));
            if retract && !world.is_in_build_limit(current) {
                break;
            }
            if !world.level.is_chunk_loaded(&current.chunk_position()) {
                return Err(format!(
                    "the contraption reaches an unloaded chunk at {}, {}, {}",
                    current.0.x, current.0.y, current.0.z
                ));
            }
            let (block, state) = world.get_block_and_state(&current);
            if !movement_necessary(block, state) {
                break;
            }
            if attachment::brittle(block, state)
                && !block.has_tag(&tag::Block::MINECRAFT_WOOL_CARPETS)
            {
                break;
            }
            if block.name == "create:mechanical_piston_head"
                && facing_of(state.id) == Some(move_dir.opposite())
            {
                break;
            }
            if !movement_allowed(world, block, state, &current) {
                if retract {
                    break;
                }
                return Err(format!(
                    "{} at {}, {}, {} cannot be moved",
                    block.name, current.0.x, current.0.y, current.0.z
                ));
            }
            if retract && state.piston_behavior == PistonBehavior::PushOnly {
                break;
            }
            search.frontier.push_back(current.0);
            if attachment::not_supportive(block, state, orientation) {
                break;
            }
        }
    }

    while let Some(at) = search.frontier.pop_front() {
        if !search.move_block(at)? {
            return Ok(None);
        }
    }

    Ok(Some(PistonGathered {
        anchor,
        initial_length: extensions_in_front,
        extension_length,
        poles,
        gathered: search.gathered,
    }))
}

fn search_with_anchoring<H: std::hash::BuildHasher>(
    world: &Arc<World>,
    anchor: Vector3<i32>,
    anchoring: Anchoring,
    ignore: &HashSet<Vector3<i32>, H>,
) -> Result<Option<Gathered>, String> {
    let anchor_pos = BlockPos(anchor);
    if !world.is_in_build_limit(anchor_pos) {
        return Err("the block is outside the build limit".to_owned());
    }
    if !world.level.is_chunk_loaded(&anchor_pos.chunk_position()) {
        return Err("the block's chunk is not loaded".to_owned());
    }
    let mut search = Search {
        world,
        anchoring,
        glue: glue_boxes(world),
        frontier: VecDeque::new(),
        visited: FxHashSet::default(),
        ignore: ignore.iter().copied().collect(),
        gathered: Gathered::default(),
    };
    let (block, state) = world.get_block_and_state(&anchor_pos);
    if !attachment::brittle(block, state) {
        search.frontier.push_back(anchor);
    }
    while let Some(at) = search.frontier.pop_front() {
        if !search.move_block(at)? {
            return Ok(None);
        }
    }
    if search.gathered.blocks.is_empty() {
        return Ok(None);
    }
    Ok(Some(search.gathered))
}

/// A search under way: the contraption's `frontier` of blocks to take,
/// those `visited`, and what it has `gathered` so far.
struct Search<'a> {
    world: &'a Arc<World>,
    /// The controller / anchoring blocks, which the contraption never takes.
    anchoring: Anchoring,
    glue: Vec<GlueBox>,
    frontier: VecDeque<Vector3<i32>>,
    visited: FxHashSet<Vector3<i32>>,
    /// Blocks another contraption of the same bearing already took.
    ignore: FxHashSet<Vector3<i32>>,
    gathered: Gathered,
}

impl Search<'_> {
    /// `Contraption.moveBlock`: takes the block at `at` and queues what it
    /// holds; `false` is Create's, a contraption left unassembled. `Err` is
    /// an `AssemblyException`.
    fn move_block(&mut self, at: Vector3<i32>) -> Result<bool, String> {
        let pos = BlockPos(at);
        if !self.visited.insert(at) {
            return Ok(true);
        }
        if self.ignore.contains(&at) {
            return Ok(true);
        }
        if !self.world.is_in_build_limit(pos) {
            return Ok(true);
        }
        if !self.world.level.is_chunk_loaded(&pos.chunk_position()) {
            return Err(format!(
                "the contraption reaches an unloaded chunk at {}, {}, {}",
                at.x, at.y, at.z
            ));
        }
        if self.anchoring.contains(at) {
            return Ok(true);
        }
        let (block, state) = self.world.get_block_and_state(&pos);
        if !movement_necessary(block, state) {
            return Ok(true);
        }
        if !movement_allowed(self.world, block, state, &pos) {
            return Err(format!(
                "{} at {}, {}, {} cannot be moved",
                block.name, pos.0.x, pos.0.y, pos.0.z
            ));
        }
        if is_chassis(block) && !self.move_chassis(block, state, &pos) {
            return Ok(false);
        }
        if !self.move_specials(&pos, block, state)? {
            return Ok(false);
        }
        self.hold_neighbours(&pos, block, state);
        self.gathered.blocks.push(at);
        if self.gathered.blocks.len() > MAX_BLOCKS_MOVED {
            return Err(format!("the contraption is over {MAX_BLOCKS_MOVED} blocks"));
        }
        Ok(true)
    }

    /// Queues `at` unless it was taken or is waiting already.
    fn queue(&mut self, at: Vector3<i32>) {
        if !self.visited.contains(&at) && !self.frontier.contains(&at) {
            self.frontier.push_back(at);
        }
    }

    /// What `moveBlock` does for the kinds of block that reach further than
    /// their faces: belts, stickers, bearings, seats, pulleys and pistons;
    /// `false` is Create's, a piston still moving.
    fn move_specials(
        &mut self,
        pos: &BlockPos,
        block: &Block,
        state: &BlockState,
    ) -> Result<bool, String> {
        let facing = facing_of(state.id);
        if block.name == "create:belt" {
            // `moveBelt`: the segments either way along the belt.
            for forward in [true, false] {
                if let Some(next) = belt::next_segment_position(self.world, pos, forward) {
                    self.queue(next.0);
                }
            }
        }
        if block.name == "create:sticker"
            && mods::state_prop(state.id, "extended") == Some("true")
            && let Some(towards) = facing
        {
            let attached = pos.offset(towards.to_offset());
            let (attached_block, attached_state) = self.world.get_block_and_state(&attached);
            if !self.visited.contains(&attached.0)
                && !attachment::not_supportive(attached_block, attached_state, towards.opposite())
            {
                self.queue(attached.0);
            }
        }
        if let Some(towards) = attachment::chest_half(block, state) {
            self.queue(pos.offset(towards.to_offset()).0);
        }
        if is_bearing(block) {
            // `moveBearing`: the block in front of a bearing within the
            // contraption comes along. One turning the same way as the
            // assembling bearing would be a contraption of its own in Create,
            // staying level on this one; not here, it turns with the rest.
            let Some(towards) = facing else {
                return Err(format!(
                    "{} at {}, {}, {} has no facing",
                    block.name, pos.0.x, pos.0.y, pos.0.z
                ));
            };
            self.queue(pos.offset(towards.to_offset()).0);
        }
        if mods::block_has_tag(block, "create:seats") {
            // `moveSeat`.
            self.gathered.seats.push(pos.0);
        }
        if block.name == "create:rope_pulley" {
            self.move_pulley(*pos);
        }
        let piston_state = mods::state_prop(state.id, "state");
        if is_piston(block) {
            // `moveMechanicalPiston`.
            if piston_state == Some("moving") {
                return Ok(false);
            }
            let Some(towards) = facing else {
                return Err(format!(
                    "a piston at {}, {}, {} has no facing",
                    pos.0.x, pos.0.y, pos.0.z
                ));
            };
            let behind = pos.offset(towards.opposite().to_offset());
            let (pole_block, pole_state) = self.world.get_block_and_state(&behind);
            if pole_block.name == "create:piston_extension_pole"
                && facing_of(pole_state.id).is_some_and(|pole| pole.to_axis() == towards.to_axis())
            {
                self.queue(behind.0);
            }
            if piston_state == Some("extended") || block.name == "create:sticky_mechanical_piston" {
                self.queue(pos.offset(towards.to_offset()).0);
            }
        }
        if block.name == "create:piston_extension_pole"
            && let Some(towards) = facing
        {
            self.move_pole(pos, towards);
        }
        if block.name == "create:mechanical_piston_head"
            && let Some(towards) = facing
        {
            self.move_head(pos, state.id, towards);
        }
        if block.name == "create:gantry_carriage"
            && let Some(towards) = facing
        {
            self.move_gantry_pinion(pos, state.id, towards);
        }
        if block.name == "create:gantry_shaft"
            && let Some(towards) = facing
        {
            self.move_gantry_shaft(pos, towards);
        }
        Ok(true)
    }

    /// The last part of `moveBlock`: the blocks around the one taken that
    /// are stuck, fastened or glued to it come along, unless they are the
    /// anchor or cannot be moved.
    fn hold_neighbours(&mut self, pos: &BlockPos, block: &Block, state: &BlockState) {
        for offset in BlockDirection::all() {
            let next = BlockPos(pos.0 + offset.to_offset());
            if self.anchoring.contains(next.0) {
                continue;
            }
            let (next_block, next_state) = self.world.get_block_and_state(&next);
            if !movement_allowed(self.world, next_block, next_state, &next) {
                continue;
            }
            let holds = self
                .glue
                .iter()
                .filter(|glue| glue.holds(*pos, next))
                .map(|glue| glue.entity_id)
                .collect::<Vec<_>>();
            let attached = attachment::attached_towards(next_block, next_state, offset.opposite())
                || super::sticker::attached_towards(
                    self.world,
                    next_block,
                    next_state.id,
                    &next,
                    offset.opposite(),
                );
            let can_stick = !attachment::brittle(next_block, next_state)
                && (attachment::stuck(block, next_block)
                    || chassis::sticks_to(block, state.id, offset)
                    || chassis::sticks_to(next_block, next_state.id, offset.opposite()))
                && state.piston_behavior != PistonBehavior::PushOnly
                && next_state.piston_behavior != PistonBehavior::PushOnly
                && !attachment::not_supportive(block, state, offset)
                && !attachment::not_supportive(next_block, next_state, offset.opposite());
            if self.visited.contains(&next.0) || !(can_stick || attached || !holds.is_empty()) {
                continue;
            }
            for entity_id in holds {
                if !self.gathered.glue.contains(&entity_id) {
                    self.gathered.glue.push(entity_id);
                }
            }
            self.queue(next.0);
        }
    }

    /// `ChassisBlockEntity.addAttachedChasses` and
    /// `getIncludedBlockPositions`: the chassis joined to this one, and the
    /// blocks its sticky sides reach. `false` is Create's: a chassis whose
    /// neighbours are not loaded.
    fn move_chassis(&mut self, block: &Block, state: &BlockState, pos: &BlockPos) -> bool {
        let Some(entity) = self.world.get_block_entity(pos) else {
            return false;
        };
        let Some(chassis) = entity
            .as_any()
            .downcast_ref::<super::chassis::ChassisBlockEntity>()
        else {
            return false;
        };
        let axis = mods::state_prop(state.id, "axis");
        for side in BlockDirection::all() {
            let next = pos.offset(side.to_offset());
            if self.visited.contains(&next.0) {
                continue;
            }
            if !self.world.level.is_chunk_loaded(&next.chunk_position()) {
                return false;
            }
            let (next_block, next_state) = self.world.get_block_and_state(&next);
            let next_axis = mods::state_prop(next_state.id, "axis");
            let joined = if block.name == "create:radial_chassis" {
                next_block.name == "create:radial_chassis" && axis == next_axis
            } else {
                is_linear_chassis(next_block) && next_block == block && axis == next_axis
            };
            if joined {
                self.queue(next.0);
            }
        }
        for included in chassis.included_block_positions(self.world, pos, state, block) {
            self.queue(included);
        }
        true
    }

    /// `movePulley`: the rope and magnet under the pulley are the
    /// contraption's whatever they touch, and the block under the rope comes
    /// along.
    fn move_pulley(&mut self, pos: BlockPos) {
        let mut rope = pos;
        for _ in 0..=MAX_ROPE_LENGTH {
            rope = rope.down();
            if !self.world.level.is_chunk_loaded(&rope.chunk_position()) {
                return;
            }
            let (block, _) = self.world.get_block_and_state(&rope);
            if block.name != "create:rope" && block.name != "create:pulley_magnet" {
                self.queue(rope.0);
                return;
            }
            self.gathered.blocks.push(rope.0);
            self.visited.insert(rope.0);
        }
    }

    /// `movePistonPole`: what a pole is part of, both ways along its axis.
    fn move_pole(&mut self, pos: &BlockPos, facing: BlockDirection) {
        for towards in [facing, facing.opposite()] {
            let next = pos.offset(towards.to_offset());
            let (block, state) = self.world.get_block_and_state(&next);
            let next_facing = facing_of(state.id);
            let along = next_facing.is_some_and(|it| it.to_axis() == towards.to_axis());
            let joined = if is_piston(block) {
                next_facing == Some(towards)
                    || (next_facing == Some(towards.opposite())
                        && mods::state_prop(state.id, "state") == Some("extended"))
            } else {
                along
                    && matches!(
                        block.name,
                        "create:piston_extension_pole" | "create:mechanical_piston_head"
                    )
            };
            if joined {
                self.queue(next.0);
            }
        }
    }

    /// `movePistonHead`: what a head is part of, behind it, and what a
    /// sticky head holds in front of it.
    fn move_head(&mut self, pos: &BlockPos, state: BlockStateId, facing: BlockDirection) {
        let behind = pos.offset(facing.opposite().to_offset());
        let (block, block_state) = self.world.get_block_and_state(&behind);
        let block_facing = facing_of(block_state.id);
        let pole = block.name == "create:piston_extension_pole"
            && block_facing.is_some_and(|it| it.to_axis() == facing.to_axis());
        let piston = is_piston(block)
            && block_facing == Some(facing)
            && mods::state_prop(block_state.id, "state") == Some("extended");
        if !self.visited.contains(&behind.0) && (pole || piston) {
            self.queue(behind.0);
        }
        if mods::state_prop(state, "type") == Some("sticky") {
            self.queue(pos.offset(facing.to_offset()).0);
        }
    }

    /// `Contraption.moveGantryPinion`: takes the block in front of the
    /// carriage and any coaxial gantry shaft on its two rotation shaft faces.
    fn move_gantry_pinion(&mut self, pos: &BlockPos, state: BlockStateId, facing: BlockDirection) {
        self.queue(pos.offset(facing.to_offset()).0);
        let along_first = mods::state_prop(state, "axis_along_first") == Some("true");
        let shaft_axis = crate::mods::create::kinetics::rotation::axis_across(facing, along_first);
        for side in BlockDirection::all() {
            if side.to_axis() != shaft_axis {
                continue;
            }
            let next = pos.offset(side.to_offset());
            let (next_block, next_state) = self.world.get_block_and_state(&next);
            if next_block.name == "create:gantry_shaft"
                && facing_of(next_state.id).is_some_and(|f| f.to_axis() == shaft_axis)
            {
                self.queue(next.0);
            }
        }
    }

    /// `Contraption.moveGantryShaft`: takes adjacent same-facing gantry shafts
    /// and any gantry carriage mounted onto this shaft.
    fn move_gantry_shaft(&mut self, pos: &BlockPos, facing: BlockDirection) {
        for side in BlockDirection::all() {
            let next = pos.offset(side.to_offset());
            let (next_block, next_state) = self.world.get_block_and_state(&next);
            if side.to_axis() == facing.to_axis() {
                if next_block.name == "create:gantry_shaft"
                    && facing_of(next_state.id) == Some(facing)
                {
                    self.queue(next.0);
                }
            } else if next_block.name == "create:gantry_carriage"
                && facing_of(next_state.id) == Some(side)
            {
                self.queue(next.0);
            }
        }
    }
}

/// `BlockMovementChecks.isMovementAllowed` over Simulated's: what pistons
/// cannot push, what Create's tags and the common
/// `c:relocation_not_supported` name, and a running bearing are not.
fn movement_allowed(world: &Arc<World>, block: &Block, state: &BlockState, pos: &BlockPos) -> bool {
    if !attachment::movement_allowed(block, state)
        || state.piston_behavior == PistonBehavior::Block
        || block.has_tag(&tag::Block::C_RELOCATION_NOT_SUPPORTED)
        || mods::block_has_tag(block, "create:non_movable")
        || mods::block_has_tag(block, "create:tracks")
    {
        return false;
    }
    if is_bearing(block) {
        return world.get_block_entity(pos).is_none_or(|entity| {
            entity
                .as_any()
                .downcast_ref::<super::bearing::MechanicalBearingBlockEntity>()
                .is_none_or(|bearing| !bearing.running())
        });
    }
    if is_piston(block) && mods::state_prop(state.id, "state") == Some("moving") {
        return false;
    }
    if block.name == "create:rope_pulley" {
        return world.get_block_entity(pos).is_none_or(|entity| {
            entity
                .as_any()
                .downcast_ref::<super::pulley::PulleyBlockEntity>()
                .is_none_or(|pulley| !pulley.is_running())
        });
    }
    if block.name == "create:elevator_pulley" {
        return world.get_block_entity(pos).is_none_or(|entity| {
            entity
                .as_any()
                .downcast_ref::<super::elevator::ElevatorPulleyBlockEntity>()
                .is_none_or(|pulley| !pulley.is_running())
        });
    }
    true
}

fn is_chassis(block: &Block) -> bool {
    matches!(
        block.name,
        "create:linear_chassis" | "create:secondary_linear_chassis" | "create:radial_chassis"
    )
}

fn is_linear_chassis(block: &Block) -> bool {
    matches!(
        block.name,
        "create:linear_chassis" | "create:secondary_linear_chassis"
    )
}

fn is_piston(block: &Block) -> bool {
    matches!(
        block.name,
        "create:mechanical_piston" | "create:sticky_mechanical_piston"
    )
}

fn is_bearing(block: &Block) -> bool {
    matches!(
        block.name,
        "create:mechanical_bearing" | "create:windmill_bearing" | "create:clockwork_bearing"
    )
}
