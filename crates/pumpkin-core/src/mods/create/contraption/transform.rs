//! Create's `StructureTransform`, as a bearing places its contraption.
//!
//! What the contraption's blocks become is here; where they land is
//! `world::sublevel`'s `Turn`. `C:` is `com.simibubi.create.content.contraptions`.

use super::chassis::{glueable_side, is_positive};
use super::{axis_of, direction};
use pumpkin_data::BlockDirection;
use pumpkin_data::block_properties::Axis;
use pumpkin_data::block_rotation::Rotation;
use pumpkin_data::mods;
use pumpkin_data::{Block, BlockStateId};

/// `StructureTransform.apply(BlockState)`.
///
/// The state a contraption's block takes once the contraption is turned by
/// `turns` right-handed quarter turns about `axis`, as it is placed. A block
/// with a transformer of its own comes first, as in Create.
#[must_use]
pub fn state(block: &Block, id: BlockStateId, axis: Axis, turns: u8) -> BlockStateId {
    let rotation = Rotation::from_index(4 - turns);
    match block.name {
        "create:linear_chassis" | "create:secondary_linear_chassis" => {
            chassis(block, id, axis, rotation, false)
        }
        "create:radial_chassis" => chassis(block, id, axis, rotation, true),
        "create:belt" => belt(block, id, axis, rotation),
        // `DirectionalAxisKineticBlock.transform`.
        "create:mechanical_saw" => directional_axis(block, id, axis, rotation, true),
        "create:deployer"
        | "create:speedometer"
        | "create:stressometer"
        | "create:gantry_carriage"
        | "create:mechanical_piston"
        | "create:sticky_mechanical_piston" => directional_axis(block, id, axis, rotation, false),
        // `DirectedDirectionalBlock.transform`.
        "create:content_observer" => directed(block, id, axis, rotation),
        _ if axis == Axis::Y => block.rotate(id, rotation).id,
        _ => general(block, id, axis, rotation),
    }
}

/// `DirectionalAxisKineticBlock.transform` and `rotate`: the facing turns
/// with the block, and a quarter turn swaps which coordinate its axis runs
/// along, about up as vanilla's turning has it. A saw's teeth, which way
/// `flipped` says they point, swap with them when the saw lies flat.
fn directional_axis(
    block: &Block,
    id: BlockStateId,
    axis: Axis,
    rotation: Rotation,
    saw: bool,
) -> BlockStateId {
    let props = props_of(block, id);
    let Some(facing) = get(&props, "facing").and_then(direction) else {
        return id;
    };
    let turned = rotate_facing(facing, axis, rotation);
    let mut props = props;
    let along_first = get(&props, "axis_along_first") == Some("true");
    let swap = if axis == Axis::Y {
        quarter(rotation)
    } else {
        turned.to_axis() == axis && quarter(rotation)
    };
    if swap {
        set(
            &mut props,
            "axis_along_first",
            if along_first { "false" } else { "true" },
        );
    }
    let flipped = get(&props, "flipped") == Some("true");
    if saw
        && facing.to_axis() == Axis::Y
        && (quarter(rotation) && (rotation == Rotation::Clockwise90) != along_first
            || rotation == Rotation::Rotate180)
    {
        set(
            &mut props,
            "flipped",
            if flipped { "false" } else { "true" },
        );
    }
    set(&mut props, "facing", name(turned));
    state_with(block, &props).unwrap_or(id)
}

/// `DirectedDirectionalBlock.transform`: the block faces what it watches,
/// and keeps facing it: off its wall when what it watches is above or
/// below.
fn directed(block: &Block, id: BlockStateId, axis: Axis, rotation: Rotation) -> BlockStateId {
    let props = props_of(block, id);
    let target = match get(&props, "target") {
        Some("floor") => Some(BlockDirection::Up),
        Some("ceiling") => Some(BlockDirection::Down),
        Some("wall") => get(&props, "facing").and_then(direction),
        _ => None,
    };
    let Some(target) = target else {
        return id;
    };
    let turned = rotate_facing(target, axis, rotation);
    let mut props = props;
    let facing = match turned {
        BlockDirection::Up | BlockDirection::Down => {
            set(
                &mut props,
                "target",
                if turned == BlockDirection::Up {
                    "ceiling"
                } else {
                    "floor"
                },
            );
            None
        }
        horizontal => {
            set(&mut props, "target", "wall");
            Some(horizontal)
        }
    };
    if let Some(facing) = facing {
        set(&mut props, "facing", name(facing));
    }
    state_with(block, &props).unwrap_or(id)
}

/// `StructureTransform.apply` for a block with no transformer of its own,
/// about a horizontal axis.
fn general(block: &Block, id: BlockStateId, axis: Axis, rotation: Rotation) -> BlockStateId {
    let props = props_of(block, id);
    if props.is_empty() {
        return id;
    }
    // `FaceAttachedHorizontalDirectionalBlock`: a button, a lever.
    if let (Some(face), Some(facing)) = (
        get(&props, "face"),
        get(&props, "facing").and_then(direction),
    ) {
        return face_attached(block, id, &props, face, facing, axis, rotation);
    }
    let facing = get(&props, "facing").and_then(direction);
    if let Some(facing) = facing
        && (has_property(block, "facing", "up") || has_property(block, "facing", "down"))
    {
        let mut props = props;
        set(
            &mut props,
            "facing",
            name(rotate_facing(facing, axis, rotation)),
        );
        return state_with(block, &props).unwrap_or(id);
    }
    if let Some(value) = get(&props, "axis").and_then(axis_of) {
        let positive = match value {
            Axis::X => BlockDirection::East,
            Axis::Y => BlockDirection::Up,
            Axis::Z => BlockDirection::South,
        };
        let mut props = props;
        set(
            &mut props,
            "axis",
            super::axis_name(rotate_facing(positive, axis, rotation).to_axis()),
        );
        return state_with(block, &props).unwrap_or(id);
    }
    if let (Some(facing), Some(half)) = (facing, get(&props, "half"))
        && get(&props, "shape").is_some()
    {
        return stairs(block, id, &props, facing, half == "bottom", axis, rotation);
    }
    if rotation != Rotation::Rotate180 {
        return id;
    }
    // Turned half way about, a block that faces along the axis still faces
    // that way; any other swings round.
    if facing.is_some_and(|facing| facing.to_axis() == axis) {
        return id;
    }
    let turned = block.rotate(id, rotation);
    let props = props_of(block, turned.id);
    match get(&props, "type") {
        Some("bottom") => set_type(block, turned.id, &props, "top"),
        Some("top") => set_type(block, turned.id, &props, "bottom"),
        _ => turned.id,
    }
}

fn set_type(
    block: &Block,
    id: BlockStateId,
    props: &[(&'static str, &'static str)],
    kind: &'static str,
) -> BlockStateId {
    let mut props = props.to_vec();
    set(&mut props, "type", kind);
    state_with(block, &props).unwrap_or(id)
}

/// `transformStairs`: a stair's facing and half follow the turn, its shape
/// is the neighbours' to say.
fn stairs(
    block: &Block,
    id: BlockStateId,
    props: &[(&'static str, &'static str)],
    mut facing: BlockDirection,
    mut bottom: bool,
    axis: Axis,
    rotation: Rotation,
) -> BlockStateId {
    if facing.to_axis() != axis {
        for _ in 0..steps(rotation) {
            if (is_positive(facing) == bottom) == (facing.to_axis() == Axis::Z) {
                bottom = !bottom;
            } else {
                facing = facing.opposite();
            }
        }
    } else if rotation == Rotation::Rotate180 {
        bottom = !bottom;
    }
    let mut props = props.to_vec();
    set(&mut props, "facing", name(facing));
    set(&mut props, "half", if bottom { "bottom" } else { "top" });
    state_with(block, &props).unwrap_or(id)
}

/// The `FaceAttachedHorizontalDirectionalBlock` branch: turned about a
/// horizontal axis, a wall-mounted block keeps its wall when that lies
/// along the turn, and otherwise goes round the corner each quarter turn.
fn face_attached(
    block: &Block,
    id: BlockStateId,
    props: &[(&'static str, &'static str)],
    mut face: &'static str,
    mut facing: BlockDirection,
    axis: Axis,
    rotation: Rotation,
) -> BlockStateId {
    if facing.to_axis() == axis && face == "wall" {
        return id;
    }
    let forced = if axis == Axis::Z {
        BlockDirection::West
    } else {
        BlockDirection::South
    };
    for _ in 0..steps(rotation) {
        let on_floor = face == "floor";
        facing = if face == "ceiling" {
            forced
        } else {
            forced.opposite()
        };
        face = if !on_floor && face != "floor" {
            "wall"
        } else if is_positive(facing) == (axis == Axis::Z) {
            "floor"
        } else {
            "ceiling"
        };
    }
    let mut props = props.to_vec();
    set(&mut props, "facing", name(facing));
    set(&mut props, "face", face);
    state_with(block, &props).unwrap_or(id)
}

/// `AbstractChassisBlock.transformInner`: the axis turns with the chassis,
/// and the sticky sides follow the faces they were on.
fn chassis(
    block: &Block,
    id: BlockStateId,
    axis: Axis,
    rotation: Rotation,
    radial: bool,
) -> BlockStateId {
    let props = props_of(block, id);
    let Some(chassis_axis) = get(&props, "axis").and_then(axis_of) else {
        return id;
    };
    if rotation == Rotation::None {
        return id;
    }
    let positive = match chassis_axis {
        Axis::X => BlockDirection::East,
        Axis::Y => BlockDirection::Up,
        Axis::Z => BlockDirection::South,
    };
    let turned_axis = rotate_facing(positive, axis, rotation).to_axis();
    let mut rotated = props.clone();
    set(&mut rotated, "axis", super::axis_name(turned_axis));
    for side in BlockDirection::all() {
        if let Some(sticky) = glueable_side(radial, turned_axis, side) {
            set(&mut rotated, sticky, "false");
        }
    }
    for side in BlockDirection::all() {
        let Some(sticky) = glueable_side(radial, chassis_axis, side) else {
            continue;
        };
        if get(&props, sticky) == Some("true")
            && let Some(turned_sticky) =
                glueable_side(radial, turned_axis, rotate_facing(side, axis, rotation))
        {
            set(&mut rotated, turned_sticky, "true");
        }
    }
    state_with(block, &rotated).unwrap_or(id)
}

/// `BeltBlock.transformInner`.
fn belt(block: &Block, id: BlockStateId, axis: Axis, rotation: Rotation) -> BlockStateId {
    let props = props_of(block, id);
    let Some(mut facing) = get(&props, "facing").and_then(direction) else {
        return id;
    };
    let Some(mut slope) = get(&props, "slope") else {
        return id;
    };
    let diagonal = matches!(slope, "upward" | "downward");
    if !diagonal {
        for _ in 0..steps(rotation) {
            let mut new_direction = facing.opposite();
            let mut new_slope = "vertical";
            if slope == "vertical" {
                if facing.to_axis() == axis {
                    new_direction = facing.rotate_counter_clockwise();
                    new_slope = "sideways";
                } else {
                    new_slope = "horizontal";
                    new_direction = facing;
                    if facing.to_axis() == Axis::Z {
                        new_direction = facing.opposite();
                    }
                }
            }
            if slope == "sideways" {
                new_direction = facing;
                if facing.to_axis() == axis {
                    new_slope = "horizontal";
                } else {
                    new_direction = facing.rotate_counter_clockwise();
                }
            }
            if slope == "horizontal" {
                new_direction = facing;
                if facing.to_axis() == axis {
                    new_slope = "sideways";
                } else if facing.to_axis() != Axis::Z {
                    new_direction = facing.opposite();
                }
            }
            facing = new_direction;
            slope = new_slope;
        }
    } else if facing.to_axis() != axis {
        for _ in 0..steps(rotation) {
            let upward = slope == "upward";
            let downward = slope == "downward";
            if (is_positive(facing) == downward) == (facing.to_axis() == Axis::Z) {
                slope = if upward { "downward" } else { "upward" };
            } else {
                facing = facing.opposite();
            }
        }
    } else if rotation == Rotation::Rotate180 {
        facing = facing.opposite();
        slope = match slope {
            "upward" => "downward",
            "downward" => "upward",
            other => other,
        };
    }
    let mut props = props;
    set(&mut props, "facing", name(facing));
    set(&mut props, "slope", slope);
    state_with(block, &props).unwrap_or(id)
}

/// `rotateFacing`: the turn, in clockwise quarter turns about `axis`, which
/// is Create's right-handed turn the other way round.
fn rotate_facing(facing: BlockDirection, axis: Axis, rotation: Rotation) -> BlockDirection {
    let mut facing = facing;
    for _ in 0..steps(rotation) {
        facing = facing.clockwise_around(axis);
    }
    facing
}

/// How many clockwise quarter turns a vanilla `Rotation` is, as Create's
/// transforms loop over its ordinal.
const fn steps(rotation: Rotation) -> u8 {
    match rotation {
        Rotation::None => 0,
        Rotation::Clockwise90 => 1,
        Rotation::Rotate180 => 2,
        Rotation::CounterClockwise90 => 3,
    }
}

/// `rotation.ordinal() % 2 == 1`: a quarter turn, which way ever.
const fn quarter(rotation: Rotation) -> bool {
    matches!(
        rotation,
        Rotation::Clockwise90 | Rotation::CounterClockwise90
    )
}

fn get(props: &[(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    props
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| *value)
}

fn set(props: &mut [(&'static str, &'static str)], key: &str, value: &'static str) {
    if let Some((_, slot)) = props.iter_mut().find(|(name, _)| *name == key) {
        *slot = value;
    }
}

/// The state's properties, vanilla's or a mod's; empty for a block with none.
fn props_of(block: &Block, id: BlockStateId) -> Vec<(&'static str, &'static str)> {
    if id.as_u32() >= BlockStateId::COUNT {
        return mods::state_props(id).to_vec();
    }
    block.properties(id).map_or_else(Vec::new, |props| {
        props
            .to_props()
            .into_iter()
            .map(|p| (p.key_str(), p.value_str()))
            .collect()
    })
}

/// The state of `block` whose properties are exactly `props`.
fn state_with(block: &Block, props: &[(&'static str, &'static str)]) -> Option<BlockStateId> {
    let first = block.states.first()?;
    if first.id.as_u32() >= BlockStateId::COUNT {
        return mods::state_with(block, props).map(|state| state.id);
    }
    let props: Vec<pumpkin_data::Property> = props
        .iter()
        .filter_map(|(key, value)| pumpkin_data::Property::from_str_pair(key, value))
        .collect();
    Some(block.from_properties(&props).to_state_id(block))
}

/// Whether any state of `block` has `property` set to `value`: a `facing`
/// that points up or down is vanilla's six-way one, not the horizontal one
/// of the same name.
fn has_property(block: &Block, property: &str, value: &str) -> bool {
    block
        .states
        .iter()
        .any(|state| get(&props_of(block, state.id), property) == Some(value))
}

const fn name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Up => "up",
        BlockDirection::Down => "down",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

#[cfg(test)]
mod tests {
    use rustc_hash::FxHashMap;

    use super::*;

    fn state_of(name: &str, props: &[(&str, &str)]) -> BlockStateId {
        crate::mods::profile::tests::install_test_profile();
        let props = props.to_vec();
        Block::from_registry_key(name)
            .and_then(|block| mods::state_with(block, &props))
            .map_or(Block::AIR.default_state.id, |state| state.id)
    }

    /// The turned state's properties, by key, so their order is no matter.
    fn turned(
        name: &str,
        props: &[(&str, &str)],
        axis: Axis,
        turns: u8,
    ) -> FxHashMap<String, String> {
        let id = state_of(name, props);
        let block = Block::from_state_id(id);
        let state = super::state(block, id, axis, turns);
        mods::state_props(state)
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn map_of(props: &[(&str, &str)]) -> FxHashMap<String, String> {
        props
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn a_saw_turned_a_quarter_about_its_own_axis_swaps_its_coordinates() {
        let props = turned(
            "create:mechanical_saw",
            &[
                ("facing", "up"),
                ("axis_along_first", "true"),
                ("flipped", "false"),
            ],
            Axis::Y,
            1,
        );
        assert_eq!(
            props,
            map_of(&[
                ("facing", "up"),
                ("axis_along_first", "false"),
                ("flipped", "true"),
            ])
        );
    }

    #[test]
    fn a_furnace_keeps_its_facing_through_a_quarter_turn_about_that_facing() {
        use pumpkin_data::Property;
        use pumpkin_data::block_properties::Facing;
        let id = Block::FURNACE.states.iter().find(|state| {
            let props = Block::FURNACE.properties(state.id);
            props.is_some_and(|props| props.to_props().contains(&Property::Facing(Facing::East)))
        });
        let id = id.unwrap_or(Block::FURNACE.default_state);
        let state = super::state(&Block::FURNACE, id.id, Axis::X, 1);
        let props = Block::FURNACE.properties(state);
        assert!(
            props.is_some_and(|props| props.to_props().contains(&Property::Facing(Facing::East)))
        );
        // Half way about the way it faces, it still faces that way; half
        // way about the other horizontal axis, it faces the other way.
        let state = super::state(&Block::FURNACE, id.id, Axis::X, 2);
        let props = Block::FURNACE.properties(state);
        assert!(
            props.is_some_and(|props| props.to_props().contains(&Property::Facing(Facing::East)))
        );
        let state = super::state(&Block::FURNACE, id.id, Axis::Z, 2);
        let props = Block::FURNACE.properties(state);
        assert!(
            props.is_some_and(|props| props.to_props().contains(&Property::Facing(Facing::West)))
        );
    }

    #[test]
    fn a_dispensers_facing_turns_with_the_contraption() {
        use pumpkin_data::Property;
        use pumpkin_data::block_properties::Facing;
        let id = Block::DISPENSER.states.iter().find(|state| {
            let props = Block::DISPENSER.properties(state.id);
            props.is_some_and(|props| props.to_props().contains(&Property::Facing(Facing::Up)))
        });
        let id = id.unwrap_or(Block::DISPENSER.default_state);
        // A right-handed quarter turn about X takes up to south.
        let state = super::state(&Block::DISPENSER, id.id, Axis::X, 1);
        let props = Block::DISPENSER.properties(state);
        assert!(
            props.is_some_and(|props| props.to_props().contains(&Property::Facing(Facing::South)))
        );
    }

    #[test]
    fn a_slab_turned_upside_down_swaps_its_half() {
        use pumpkin_data::Property;
        use pumpkin_data::block_properties::SlabType;
        let bottom = Block::STONE_SLAB.states.iter().find(|state| {
            Block::STONE_SLAB
                .properties(state.id)
                .is_some_and(|props| props.to_props().contains(&Property::SlabType(SlabType::Bottom)))
        });
        let bottom = bottom.unwrap_or(Block::STONE_SLAB.default_state);
        let state = super::state(&Block::STONE_SLAB, bottom.id, Axis::X, 2);
        assert!(
            Block::STONE_SLAB
                .properties(state)
                .is_some_and(|props| props.to_props().contains(&Property::SlabType(SlabType::Top)))
        );
        // A quarter turn about a horizontal axis leaves it alone.
        let state = super::state(&Block::STONE_SLAB, bottom.id, Axis::Z, 1);
        assert!(
            Block::STONE_SLAB
                .properties(state)
                .is_some_and(|props| props.to_props().contains(&Property::SlabType(SlabType::Bottom)))
        );
    }

    #[test]
    fn a_chassis_sticky_sides_follow_their_faces() {
        let props = turned(
            "create:linear_chassis",
            &[
                ("axis", "y"),
                ("sticky_top", "true"),
                ("sticky_bottom", "false"),
            ],
            Axis::Z,
            1,
        );
        assert_eq!(
            props,
            map_of(&[
                ("axis", "x"),
                ("sticky_top", "false"),
                ("sticky_bottom", "true")
            ])
        );
        let props = turned(
            "create:radial_chassis",
            &[
                ("axis", "y"),
                ("sticky_north", "false"),
                ("sticky_south", "false"),
                ("sticky_east", "true"),
                ("sticky_west", "false"),
            ],
            Axis::Y,
            1,
        );
        assert_eq!(
            props,
            map_of(&[
                ("axis", "y"),
                ("sticky_north", "true"),
                ("sticky_south", "false"),
                ("sticky_east", "false"),
                ("sticky_west", "false"),
            ])
        );
    }
}
