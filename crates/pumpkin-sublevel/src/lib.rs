//! Native sub-level physics: rigid bodies that give a sub-level its pose.
//!
//! A sub-level is a plot of real chunks parked at remote coordinates (see
//! `pumpkin-core`'s `world::sublevel`); this crate only simulates the body
//! whose transform places that plot in the world. It knows nothing about
//! chunks, blocks or entities: the host describes a sub-level with a
//! [`Content`] of block-sized [`Voxel`]s and hands it the [`Voxel`]s of the
//! world around the body, its surroundings, whenever it moves.
//!
//! A sub-level stays where it was spawned until it has both content and
//! surroundings. Then it flies: it falls under [`GRAVITY`], bumps into the
//! blocks around it and into other sub-levels, rests on them, and the
//! balloons, thrusters and lift surfaces in its content act on it (see
//! `aero`). Every hit is reported as an [`Impact`] for the host to break
//! fragile blocks and the like.
//!
//! Threading: everything here runs sequentially on the world tick thread.
//! `rapier3d` is built without the `parallel` feature, so stepping never
//! dispatches onto rayon and cannot compete with the chunk generation pool.

mod aero;
mod rope;
mod voxel;

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_1_SQRT_2;
use std::num::NonZeroUsize;
use std::sync::Mutex;

use aero::PersistentForce;
pub use aero::{
    Air, Analysed, Balloon, ClientBalloonInfo, Content, GAS_GONE, GRAVITY, Measure,
    THRUSTER_AIRFLOW, THRUSTER_THRUST, UNIVERSAL_DRAG, balloon_cells, cast_of,
};
pub use aero::{Cast, Cells};
pub use rope::{RopeEnd, RopeStrand};

pub use voxel::{FloatingMaterial, Material, MaterialBox, Voxel, VoxelKind, VoxelShape};

use rapier3d::na::{Matrix3, Quaternion, Unit, UnitQuaternion, Vector3};
use rapier3d::prelude::*;

/// Sable gives sub-level colliders a friction of 0.525, which rapier
/// averages with the ground's 0.5 into 0.5125, then multiplies by the two
/// blocks' own friction. Rapier combines friction by multiplying the two
/// colliders' values, so each side carries a square root's share of the
/// pair's value.
const CONTENT_FRICTION: f32 = 0.525;
const GROUND_VS_CONTENT_FRICTION: f32 = 0.5125;

/// Seconds per world tick; each tick is [`SUBSTEPS`] physics steps, as in
/// Sable.
pub const TICK_DT: f32 = 1.0 / 20.0;
pub const SUBSTEPS: usize = 2;
pub const SUBSTEP_DT: f32 = TICK_DT / SUBSTEPS as f32;

/// The world is collided this many blocks beyond a sub-level's own blocks,
/// so a sub-level meets the terrain it is about to touch.
const SURROUNDINGS_MARGIN: f32 = 4.0;
/// A sub-level's velocity carries it this far ahead of its blocks when
/// deciding what surroundings to ask for.
const SURROUNDINGS_LOOKAHEAD: f32 = 0.25;
const SURROUNDINGS_LOOKAHEAD_CAP: f32 = 20.0;
/// Surroundings stay valid until the sub-level's blocks leave the inner
/// half of the margin.
const SURROUNDINGS_REFRESH: f32 = SURROUNDINGS_MARGIN / 2.0;
/// The static world is shared between sub-levels: its colliders are built
/// once per cell of this many blocks, and a sub-level's surroundings are the
/// cells its region covers. A private copy per sub-level would overlap its
/// neighbours' copies, and a body resting on several copies of the same
/// ground solves the one contact once per copy.
const STATIC_CELL: i32 = 16;
/// Sable's `sub_level_remove_min` and `sub_level_remove_max`: a sub-level
/// whose blocks pass either height is removed.
const REMOVE_MIN_Y: f32 = -10_000.0;
const REMOVE_MAX_Y: f32 = 100_000.0;
/// Contacts slower than this, in blocks per second, are resting rather than
/// hits, and go unreported.
const IMPACT_MIN_SPEED: f32 = 0.5;

/// What of a cell's blocks its static colliders are built from. Samples of
/// one cell by different sub-levels, or at different times, agree on it
/// unless the world changed.
fn static_signature(voxels: &[Voxel]) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut ordered: Vec<&Voxel> = voxels.iter().collect();
    ordered.sort_unstable_by_key(|voxel| voxel.position);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for voxel in ordered {
        voxel.position.hash(&mut hasher);
        match &voxel.shape {
            VoxelShape::Cube => 0u8.hash(&mut hasher),
            VoxelShape::Boxes(boxes) => {
                1u8.hash(&mut hasher);
                for b in boxes {
                    for value in b {
                        value.to_bits().hash(&mut hasher);
                    }
                }
            }
            VoxelShape::None => 2u8.hash(&mut hasher),
        }
        voxel.material.friction.to_bits().hash(&mut hasher);
        voxel.material.restitution.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// A sub-level's own colliders meet the static world, other sub-levels and
/// rope points, never their own body; the static world meets sub-levels and
/// rope points.
fn content_groups() -> InteractionGroups {
    InteractionGroups::new(
        Group::GROUP_1,
        Group::GROUP_1 | Group::GROUP_2 | Group::GROUP_3,
    )
}
fn static_groups() -> InteractionGroups {
    InteractionGroups::new(Group::GROUP_2, Group::GROUP_1 | Group::GROUP_3)
}

/// Sable's integration parameters: two 25 ms steps per tick, stiff and
/// well-damped contacts, a thorough solver, and islands too small to sleep.
fn integration_parameters() -> IntegrationParameters {
    IntegrationParameters {
        dt: SUBSTEP_DT,
        contact_natural_frequency: 40.0,
        contact_damping_ratio: 5.0,
        num_solver_iterations: NonZeroUsize::new(18).unwrap_or(NonZeroUsize::MIN),
        num_internal_pgs_iterations: 2,
        num_internal_stabilization_iterations: 2,
        min_island_size: 128,
        max_ccd_substeps: 3,
        normalized_prediction_distance: 0.005,
        normalized_max_corrective_velocity: 50.0,
        normalized_allowed_linear_error: 0.0025,
        ..Default::default()
    }
}

/// A view of one body after a step, in blocks and blocks per second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodySnapshot {
    pub id: u32,
    pub position: [f32; 3],
    /// Body rotation as a quaternion, `(x, y, z, w)`.
    pub rotation: [f32; 4],
    pub linear_velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
}

/// A sub-level's turn about its pivot, as [`Hold::Spun`] keeps it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spin {
    /// The world axis through the pivot it turns about, as a unit vector.
    pub axis: [f32; 3],
    /// How far it has turned, in radians from the pose it had when the turn
    /// began, within `[0, 2π)`.
    pub angle: f32,
    /// Radians per second.
    pub speed: f32,
}

/// What the host should sample around a sub-level: every block in the
/// inclusive block range, as [`Voxel`]s counted from `min`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurroundingsRequest {
    pub min: [i32; 3],
    pub max: [i32; 3],
}

impl SurroundingsRequest {
    /// The request grown to whole [`STATIC_CELL`]s, so that every cell it
    /// covers is sampled in full and can be shared.
    #[must_use]
    const fn aligned(self) -> Self {
        let mut min = self.min;
        let mut max = self.max;
        let mut axis = 0;
        while axis < 3 {
            min[axis] = min[axis].div_euclid(STATIC_CELL) * STATIC_CELL;
            max[axis] = (max[axis].div_euclid(STATIC_CELL) + 1) * STATIC_CELL - 1;
            axis += 1;
        }
        Self { min, max }
    }

    /// The lower corners of the cells covering the (aligned) request.
    fn cells(self) -> impl Iterator<Item = [i32; 3]> {
        let (min, max) = (self.aligned().min, self.aligned().max);
        let span = STATIC_CELL as usize;
        (min[0]..=max[0]).step_by(span).flat_map(move |x| {
            (min[1]..=max[1])
                .step_by(span)
                .flat_map(move |y| (min[2]..=max[2]).step_by(span).map(move |z| [x, y, z]))
        })
    }

    /// The cell holding a world block.
    const fn cell_of(pos: [i32; 3]) -> [i32; 3] {
        let mut cell = pos;
        let mut axis = 0;
        while axis < 3 {
            cell[axis] = cell[axis].div_euclid(STATIC_CELL) * STATIC_CELL;
            axis += 1;
        }
        cell
    }
}

/// What a sub-level's block ran into, for the host to act on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Impact {
    pub sublevel: u32,
    /// Where the block met what it hit, in the world.
    pub point: [f32; 3],
    /// How fast the block and what it hit were closing on each other, in
    /// blocks per second, when the substep began.
    pub speed: f32,
    /// The whole contact's impulse over the substep, in block masses times
    /// blocks per second, and the masses of the two bodies that met (the
    /// world's is infinite): a knock hard for its mass sounds.
    pub impulse: f32,
    pub mass: f32,
    pub other_mass: f32,
    /// The sub-level's block that hit, in its grid coordinates.
    pub block: [i32; 3],
    /// What it hit.
    pub target: ImpactTarget,
}

/// The far side of an [`Impact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImpactTarget {
    /// A block of the world, in world coordinates.
    World([i32; 3]),
    /// A block of another sub-level, in that sub-level's grid coordinates.
    SubLevel { id: u32, block: [i32; 3] },
}

/// What one tick of the simulation produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub bodies: Vec<BodySnapshot>,
    pub impacts: Vec<Impact>,
    /// Sub-levels whose bodies lost their footing in the numbers this tick,
    /// a pose or velocity that is not a number or far outside any world,
    /// and were put back where they last were, at rest.
    pub recovered: Vec<u32>,
    /// Sub-levels whose blocks left the heights Sable lets sub-levels exist
    /// at.
    pub gone: Vec<u32>,
    /// Every spring's [`Spring::snapping_time`] after the tick, in the
    /// order they were set.
    pub snapping: Vec<f32>,
}

/// Beyond this, in blocks or blocks per second, a body's place or motion is
/// no world's: Sable drops sub-levels that leave its height limits.
const SANITY_LIMIT: f32 = 1.0e6;

fn sane(values: [f32; 3]) -> bool {
    values
        .iter()
        .all(|value| value.is_finite() && value.abs() < SANITY_LIMIT)
}

/// Where a sub-level is being steered to, as Sable's disassembly drives
/// it: turned to a given orientation and brought onto the blocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Alignment {
    /// The orientation as a quaternion, `(x, y, z, w)`.
    pub orientation: [f32; 4],
    /// Where within its block the pivot comes to rest once there, per
    /// axis: a pivot at a block's centre has `[0.5; 3]`, one at a corner
    /// `[0.0; 3]`. The pivot is brought onto that place.
    pub offset: [f32; 3],
}

/// How the alignment turns a sub-level: towards so many radians per second
/// per radian still to turn, at most `MAX_ALIGN_TURN_SPEED`, and as fast as
/// `ALIGN_TURN_RESPONSE` closes the gap to that. Sable's own turn motor is
/// stiffer than a free body can take at this substep: it oscillates. This
/// settles within a few ticks, and still out-turns the friction of a
/// sub-level resting on the ground.
const ALIGN_TURN_SPEED: f32 = 8.0;
const MAX_ALIGN_TURN_SPEED: f32 = 8.0;
const ALIGN_TURN_RESPONSE: f32 = 40.0;
/// How it slides the pivot onto its place in the blocks: Simulated's
/// `LINEAR_STIFFNESS` and `LINEAR_DAMPING`, per block and per block per
/// second of error. The most it accelerates a sub-level is kept down to
/// what the substep takes; it still outdoes gravity and ground friction on
/// a resting sub-level many times, as Sable's motor does.
const ALIGN_SHIFT_STIFFNESS: f32 = 1000.0;
const ALIGN_SHIFT_DAMPING: f32 = 50.0;
const MAX_ALIGN_SHIFT: f32 = 100.0;

/// What the creative physics staff does to a sub-level, as Simulated's
/// `PhysicsStaffServerHandler` keeps it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hold {
    /// Held in place where it was locked.
    Locked,
    /// Pulled so that the point `anchor` of its content, in the body's
    /// own coordinates, comes to `goal` in the world, while the body is
    /// turned to `orientation`, a quaternion `(x, y, z, w)`.
    Dragged {
        anchor: Vector3<f32>,
        goal: Vector3<f32>,
        orientation: Quaternion<f32>,
    },
    /// Turned about its pivot, as Create's bearings turn a contraption: the
    /// body stays on its pivot and turns about the world `axis` through it,
    /// from the orientation it had when the turn began, at `speed` radians
    /// per second, through whatever stands in the way, as a rotating
    /// contraption does (`supportsTerrainCollision`). `angle` is how far it
    /// has turned.
    Spun {
        axis: Unit<Vector3<f32>>,
        angle: f32,
        speed: f32,
        initial: UnitQuaternion<f32>,
    },
}

/// Simulated's `physics_staff_linear_stiffness` and
/// `physics_staff_linear_damping`: the gains of the motors that pull a
/// dragged sub-level.
const STAFF_LINEAR_STIFFNESS: f32 = 2650.0;
const STAFF_LINEAR_DAMPING: f32 = 125.0;
/// Simulated's `physics_staff_angular_stiffness` and
/// `physics_staff_angular_damping`.
const STAFF_ANGULAR_STIFFNESS: f32 = 10_000.0;
const STAFF_ANGULAR_DAMPING: f32 = 850.0;

/// A handle's pull on a sub-level, as Simulated's `HandleConstraint` sets
/// it every physics tick: the point `anchor` of the content, in the body's
/// own coordinates, is drawn to `goal` in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pull {
    pub sublevel: u32,
    pub anchor: [f32; 3],
    pub goal: [f32; 3],
}

/// Simulated's `HandleConstraint.CONSTRAINT_STIFFNESS` and
/// `CONSTRAINT_DAMPING`: the gains of the motors that pull a sub-level
/// held by a handle.
const PULL_STIFFNESS: f32 = 240.0;
const PULL_DAMPING: f32 = 30.0;
/// How a handle's pull damps turning, for which it has no stiffness.
const PULL_ANGULAR_DAMPING: f32 = 4.5;
/// Simulated's `handleMaxForce`: the most any of a handle's motors pulls
/// with, whatever the sub-level weighs.
const PULL_MAX_FORCE: f32 = 120.0;

/// The merging glue's spring: Sable's fixed constraint gives its joint a
/// natural frequency of 550 Hz and a damping ratio of 4, which keeps the
/// partner glued to where the glue draws it. Upstream rapier has no spring
/// per joint, so the motors stand in: stiff enough to follow the glue's
/// drawing within its ten ticks, damped about critically, and pulling with
/// at most so much acceleration times the two bodies' reduced mass, so
/// that a piece drawn in through the ground cannot push the other through
/// it.
const MERGE_STIFFNESS: f32 = 2400.0;
const MERGE_DAMPING: f32 = 100.0;
const MERGE_TURN_STIFFNESS: f32 = 400.0;
const MERGE_TURN_DAMPING: f32 = 40.0;
const MERGE_MAX_ACCELERATION: f32 = 100.0;

/// A vector as a unit vector, as a joint's axis has to be.
fn axis(vector: [f32; 3]) -> Unit<Vector3<f32>> {
    Unit::new_normalize(Vector3::new(vector[0], vector[1], vector[2]))
}

/// Simulated's spring, as `SpringBlockEntity.sable$physicsTick` acts on
/// it every physics step: it draws its two ends together.
///
/// `centre` is the middle of its block a quarter of a block back towards
/// what it is fastened to, and `facing` the way out of that, in the
/// sub-level's own coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub sublevel: u32,
    pub centre: [f32; 3],
    pub facing: [f32; 3],
    pub size: SpringSize,
    /// `DesiredLength`, which the spring falls short of by
    /// `SPRING_REST_OFFSET`.
    pub desired_length: f32,
    /// `snappingTime`: for how long the spring has been stretched past its
    /// snapping distance.
    pub snapping_time: f32,
    pub other: SpringEnd,
}

/// `SpringBlock.Size`.
///
/// A large spring works eight times as hard as a medium one, a small one
/// half as hard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpringSize {
    Small,
    Medium,
    Large,
}

impl SpringSize {
    const fn scale(self) -> f32 {
        match self {
            Self::Small => 0.5,
            Self::Medium => 1.0,
            Self::Large => 8.0,
        }
    }
}

/// The other end of a [`Spring`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpringEnd {
    /// A spring on another sub-level: `centre` and `facing` as its own,
    /// and `block` the middle of the block it is in.
    SubLevel {
        sublevel: u32,
        centre: [f32; 3],
        block: [f32; 3],
        facing: [f32; 3],
    },
    /// A spring in the world: the middle of its block, and the way it
    /// points.
    World { block: [f32; 3], facing: [f32; 3] },
}

/// Simulated's merging glue at work: the constraint between the
/// controller's sub-level and its partner's, set anew every tick as the
/// glue draws the partner to where the two will be one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Merge {
    /// The sub-level of the glue that controls the merge; its body carries
    /// the first frame.
    pub controller: u32,
    /// The sub-level drawn in; its body carries the second frame.
    pub partner: u32,
    /// Where the partner's glue is to sit, in the controller's own
    /// coordinates, and how it is to be turned there: `(x, y, z, w)`.
    pub seat: [f32; 3],
    pub turn: [f32; 4],
    /// The partner glue's centre in the partner's own coordinates.
    pub glue: [f32; 3],
}

/// Simulated's `FixedConstraintConfiguration` as a docked pair sets it.
///
/// The sub-level of the first connector's craft (the world's when `None`)
/// is pinned to the other's, the first frame at the first connector's tip,
/// the second at the other's, turned as the two crafts are to stand to each
/// other. Set anew every tick while the pair locks, the frames moving from
/// where the crafts are to where they dock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dock {
    pub base: Option<u32>,
    /// The other connector's sub-level; `None` for one in the world.
    pub plate: Option<u32>,
    /// The first connector's tip in the base's own coordinates (the
    /// world's without a base), and how the second frame is to be turned
    /// there: `(x, y, z, w)`.
    pub seat: [f32; 3],
    pub turn: [f32; 4],
    /// The other connector's tip in the plate's own coordinates.
    pub glue: [f32; 3],
}

/// Simulated's swivel bearing at work: a hinge with a servo.
///
/// The hinge joins the sub-level the bearing stands on (or the world) and
/// the plate sub-level it assembled, about the way the bearing faces; a
/// locked bearing holds its plate at its target angle with the servo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swivel {
    /// The sub-level the bearing stands on; `None` in the world.
    pub base: Option<u32>,
    /// The plate sub-level.
    pub plate: u32,
    /// The hinge's point, in front of the bearing: in the base's own
    /// coordinates, or in the world's without a base. The axis is the way
    /// the bearing faces, in the base's coordinates.
    pub anchor: [f32; 3],
    pub axis: [f32; 3],
    /// The same point in the plate's own coordinates, and the way its link
    /// block faces there.
    pub attach: [f32; 3],
    pub plate_axis: [f32; 3],
    /// The servo: the angle it holds the plate at, in radians from the
    /// assembled pose, and the motor's stiffness and damping, per unit
    /// inertia as Sable's are per its total.
    pub goal: f32,
    pub stiffness: f32,
    pub damping: f32,
}

/// How a spring damps the speed its ends close at, how hard it pulls
/// towards the length it rests at, how hard it turns the ends to face each
/// other over a step, and how it damps spinning about itself: each a
/// literal in `SpringBlockEntity.sable$physicsTick`.
const SPRING_DAMPING: f32 = 4.5;
const SPRING_STIFFNESS: f32 = 145.0;
const SPRING_ALIGNMENT: f32 = 20.0;
const SPRING_SPIN_DAMPING: f32 = 2.0;
/// What the spring takes off `DesiredLength` to find the length it rests
/// at.
const SPRING_REST_OFFSET: f32 = 0.75;
/// `getSnappingDistance`: stretched past `DesiredLength` times four, and
/// two blocks more, a spring is on its way to snapping.
const SNAP_FACTOR: f32 = 4.0;
const SNAP_MARGIN: f32 = 2.0;

/// Simulated's `MagnetPair`, as `MagnetMap.physicsTick` runs it every
/// physics step: two magnets that act on each other by the moments their
/// signal gives them.
///
/// A sub-level's `centre` is the middle of its block and `moment` the way
/// it faces, as long as its strength, both in the sub-level's own
/// coordinates; a world magnet's are the world's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MagnetPair {
    pub first: MagnetEnd,
    pub second: MagnetEnd,
}

impl MagnetPair {
    /// Its two ends, in order.
    const fn ends(self) -> [MagnetEnd; 2] {
        [self.first, self.second]
    }
}

/// One end of a [`MagnetPair`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MagnetEnd {
    SubLevel {
        sublevel: u32,
        centre: [f32; 3],
        moment: [f32; 3],
    },
    World {
        centre: [f32; 3],
        moment: [f32; 3],
    },
}

/// `MagnetPair.canConnect`: magnets less than eight blocks apart act on
/// each other.
const MAGNET_RANGE: f32 = 8.0;

/// Simulated's `DockingConnectorPair`, a `MagnetPair` of its own: two
/// extended connectors less than four blocks apart, facing each other, draw
/// what they stand on together and turn it to dock.
///
/// Each end's `centre` is its `getMagnetPosition`, the middle of its block
/// a block and two fifths out along the way it faces, in its sub-level's own
/// coordinates (the world's for one in the world); `closest` is each
/// connector's `closestPairDistance`, and `facing` each one's
/// `getOrientation`, `Direction.getRotation` of the way it faces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockPair {
    pub first: MagnetEnd,
    pub second: MagnetEnd,
    pub closest: [f32; 2],
    pub facing: [[f32; 4]; 2],
}

impl DockPair {
    /// Its two ends, in order.
    const fn ends(self) -> [MagnetEnd; 2] {
        [self.first, self.second]
    }
}

/// `DockingConnectorPair.canConnect`: connectors less than four blocks
/// apart act on each other.
const DOCKING_RANGE: f32 = 4.0;
/// `DockingConnectorPair.getDampingRatio`.
const DOCKING_DAMPING: f32 = 0.8;
/// The half turns `GridQuats.REAL.opposite()` holds, as `(x, y, z, w)`: a
/// pair turns its ends towards the half turn nearest how they stand to each
/// other, so a connector docks onto one whose craft is upside down as well.
const OPPOSITE_GRID: [[f32; 4]; 6] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0.0],
    [FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2, 0.0],
    [FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0.0, 0.0],
];

/// A propeller's push on its sub-level, as `BlockEntitySubLevelPropellerActor
/// .applyForces` queues it: a force in the world, at a point in the world,
/// for as long as the host keeps handing it over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thrust {
    pub sublevel: u32,
    /// The middle of the propeller's block, in the world.
    pub point: [f32; 3],
    /// `getScaledThrust` along the way the propeller faces, in the world.
    pub force: [f32; 3],
}
/// `redstoneMagnetLinearAccelerationClamping` and
/// `redstoneMagnetAngularAccelerationClamping`: the most a pair may speed
/// its ends up, or set them turning, in a second.
const MAGNET_LINEAR_LIMIT: f32 = 500.0;
const MAGNET_ANGULAR_LIMIT: f32 = 50.0;

/// What a collider is: a box of a sub-level's content, or of the static
/// surroundings sampled for one. Encoded in rapier's `user_data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Content { sublevel: u32, index: u32 },
    Static { sublevel: u32, index: u32 },
}

impl Tag {
    fn encode(self) -> u128 {
        let (kind, sublevel, index): (u32, u32, u32) = match self {
            Self::Content { sublevel, index } => (1, sublevel, index),
            Self::Static { sublevel, index } => (2, sublevel, index),
        };
        (u128::from(kind) << 64) | (u128::from(sublevel) << 32) | u128::from(index)
    }

    fn decode(data: u128) -> Option<Self> {
        let sublevel = u32::try_from((data >> 32) & 0xFFFF_FFFF).ok()?;
        let index = u32::try_from(data & 0xFFFF_FFFF).ok()?;
        match (data >> 64) & 0xFFFF_FFFF {
            1 => Some(Self::Content { sublevel, index }),
            2 => Some(Self::Static { sublevel, index }),
            _ => None,
        }
    }
}

struct SubLevel {
    id: u32,
    body: RigidBodyHandle,
    /// Colliders carrying the body's mass, one per box of content.
    colliders: Vec<ColliderHandle>,
    content: Option<Analysed>,
    /// The pivot's offset from the content grid's corner, in blocks.
    pivot_offset: [f32; 3],
    /// The static world sampled around the body: its colliders and the
    /// region they fill.
    surroundings: Option<Surroundings>,
    surroundings_pending: Option<SurroundingsRequest>,
    /// A world block within the surroundings changed since they were taken.
    refresh: bool,
    /// Forces working on the body for the whole tick, figured out once.
    persistent: Vec<PersistentForce>,
    /// Set while the body is steered to an orientation and onto the blocks.
    alignment: Option<Alignment>,
    /// Set while the physics staff holds the body.
    hold: Option<Hold>,
    /// The constraint that holds it, while one does.
    hold_joint: Option<ImpulseJointHandle>,
    /// The body's pose at the start of the tick, to fall back on.
    last_pose: (Isometry<f32>, bool),
    throttle: f32,
    /// The body feels gravity and air.
    active: bool,
}

struct Surroundings {
    region: SurroundingsRequest,
    /// The cells of the shared static world the region covers.
    cells: Vec<[i32; 3]>,
    /// The world blocks holding liquid, which the body floats in.
    liquids: HashSet<[i32; 3]>,
}

/// One cell of the shared static world: the colliders of its blocks, the
/// sub-levels whose surroundings cover it, and what its blocks were when
/// they were built.
struct StaticCell {
    colliders: Vec<ColliderHandle>,
    users: usize,
    signature: u64,
}

/// Records the contact manifolds between sub-levels and what they hit while
/// the pipeline steps, with the velocities the bodies entered the substep
/// with.
#[derive(Default)]
struct ImpactCollector {
    manifolds: Mutex<Vec<RecordedManifold>>,
    before: HashMap<RigidBodyHandle, (Vector<f32>, Vector<f32>)>,
}

struct RecordedManifold {
    first: ColliderHandle,
    second: ColliderHandle,
    /// World-space contact points on the faces that met.
    points: Vec<[f32; 3]>,
    /// World-space contact normal, pointing out of the first collider.
    normal: [f32; 3],
    /// The two bodies' linear and angular velocities before the substep.
    velocities: [(Vector<f32>, Vector<f32>); 2],
    /// The whole manifold's impulse over the substep.
    impulse: f32,
}

impl EventHandler for ImpactCollector {
    fn handle_collision_event(
        &self,
        _bodies: &RigidBodySet,
        _colliders: &ColliderSet,
        _event: CollisionEvent,
        _contact_pair: Option<&ContactPair>,
    ) {
    }

    fn handle_contact_force_event(
        &self,
        _dt: Real,
        _bodies: &RigidBodySet,
        colliders: &ColliderSet,
        contact_pair: &ContactPair,
        _total_force_magnitude: Real,
    ) {
        let Some(first) = colliders.get(contact_pair.collider1) else {
            return;
        };
        let Some(second) = colliders.get(contact_pair.collider2) else {
            return;
        };
        // A resting contact fires every substep. One that cannot close at a
        // hit's speed anywhere on the colliders is left unrecorded, before
        // the work of describing it; the exact speed is still decided per
        // block from what the bodies brought to the step.
        let reach = |collider: &Collider| {
            collider
                .shape()
                .as_cuboid()
                .map_or(f32::INFINITY, |cuboid| cuboid.half_extents.norm())
        };
        let (reach_a, reach_b) = (reach(first), reach(second));
        // By the time this runs the solver has already stilled the bodies,
        // so the speed of the hit comes from what they brought to the step.
        let entering = |body: Option<RigidBodyHandle>| {
            body.and_then(|body| self.before.get(&body).copied())
                .unwrap_or_default()
        };
        if contact_pair.manifolds.iter().all(|manifold| {
            let (linear_a, angular_a) = entering(manifold.data.rigid_body1);
            let (linear_b, angular_b) = entering(manifold.data.rigid_body2);
            (linear_a - linear_b).norm() + angular_a.norm() * reach_a + angular_b.norm() * reach_b
                < IMPACT_MIN_SPEED
        }) {
            return;
        }
        let mut manifolds = self
            .manifolds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for manifold in &contact_pair.manifolds {
            let mut impulse = 0.0;
            let points = manifold
                .contacts()
                .iter()
                .filter(|contact| {
                    impulse += contact.data.impulse;
                    contact.data.impulse > 0.0
                })
                .map(|contact| {
                    let point = first.position() * contact.local_p1;
                    [point.x, point.y, point.z]
                })
                .collect::<Vec<_>>();
            if points.is_empty() {
                continue;
            }
            manifolds.push(RecordedManifold {
                first: contact_pair.collider1,
                second: contact_pair.collider2,
                points,
                normal: [
                    manifold.data.normal.x,
                    manifold.data.normal.y,
                    manifold.data.normal.z,
                ],
                velocities: [
                    entering(manifold.data.rigid_body1),
                    entering(manifold.data.rigid_body2),
                ],
                impulse,
            });
        }
    }
}

pub struct SubLevelSystem {
    bodies: RigidBodySet,
    colliders: ColliderSet,
    islands: IslandManager,
    broad_phase: BroadPhaseMultiSap,
    narrow_phase: NarrowPhase,
    impulse_joints: ImpulseJointSet,
    multibody_joints: MultibodyJointSet,
    ccd_solver: CCDSolver,
    pipeline: PhysicsPipeline,
    gravity: Vector<f32>,
    integration: IntegrationParameters,
    air: Air,
    /// The fixed body the staff's constraints tie a sub-level to.
    ground: RigidBodyHandle,
    /// The joints of the handles' pulls, which the host replaces every tick.
    pulls: Vec<ImpulseJointHandle>,
    /// The joints of the merging glues, which the host replaces every tick.
    merges: Vec<ImpulseJointHandle>,
    /// The joints of the docked connector pairs, which the host replaces
    /// every tick while a pair locks.
    docks: Vec<ImpulseJointHandle>,
    /// The hinges of the swivel bearings, which the host replaces every
    /// tick with the servo the bearings set.
    swivels: Vec<ImpulseJointHandle>,
    /// The springs between sub-levels and the world, which the host
    /// replaces every tick, and how long each has been stretched.
    springs: Vec<Spring>,
    snapping: Vec<f32>,
    /// The magnet pairs, which the host replaces every tick.
    magnets: Vec<MagnetPair>,
    /// The docking connector pairs, which the host replaces every tick.
    dock_pairs: Vec<DockPair>,
    /// The ropes, which the host describes every tick and the scene keeps.
    ropes: HashMap<u128, rope::Rope>,
    /// The propellers' pushes, which the host replaces every tick.
    thrusts: Vec<Thrust>,
    sublevels: Vec<SubLevel>,
    /// Where each sub-level's record sits in `sublevels`, by id: the step
    /// looks sub-levels up by id for every contact.
    index_of_id: HashMap<u32, usize>,
    next_id: u32,
    /// The static world, shared between sub-levels by cell.
    static_cells: HashMap<[i32; 3], StaticCell>,
    impacts: ImpactCollector,
    /// Collider friction values that multiply to Sable's pair frictions.
    content_friction_factor: f32,
    static_friction_factor: f32,
}

impl Default for SubLevelSystem {
    fn default() -> Self {
        Self::new(Air::default())
    }
}

impl SubLevelSystem {
    #[must_use]
    pub fn new(air: Air) -> Self {
        let content_friction_factor = CONTENT_FRICTION.sqrt();
        let mut system = Self {
            content_friction_factor,
            static_friction_factor: GROUND_VS_CONTENT_FRICTION / content_friction_factor,
            bodies: RigidBodySet::new(),
            colliders: ColliderSet::new(),
            islands: IslandManager::new(),
            broad_phase: BroadPhaseMultiSap::new(),
            narrow_phase: NarrowPhase::new(),
            impulse_joints: ImpulseJointSet::new(),
            multibody_joints: MultibodyJointSet::new(),
            ccd_solver: CCDSolver::new(),
            pipeline: PhysicsPipeline::new(),
            gravity: Vector::new(0.0, -GRAVITY, 0.0),
            integration: integration_parameters(),
            air,
            sublevels: Vec::new(),
            ground: RigidBodyHandle::invalid(),
            pulls: Vec::new(),
            merges: Vec::new(),
            docks: Vec::new(),
            swivels: Vec::new(),
            springs: Vec::new(),
            snapping: Vec::new(),
            magnets: Vec::new(),
            dock_pairs: Vec::new(),
            ropes: HashMap::new(),
            thrusts: Vec::new(),
            next_id: 1,
            index_of_id: HashMap::new(),
            static_cells: HashMap::new(),
            impacts: ImpactCollector::default(),
        };
        system.ground = system.bodies.insert(RigidBodyBuilder::fixed().build());
        system
    }

    /// Spawns a massless dynamic body at `position`. It stays where it is
    /// until [`Self::set_content`] gives it blocks to carry.
    pub fn spawn(&mut self, position: [f32; 3]) -> u32 {
        let id = self.next_id;
        self.next_id += 1;

        let iso = Isometry::translation(position[0], position[1], position[2]);
        let body = RigidBodyBuilder::dynamic()
            .position(iso)
            .gravity_scale(0.0)
            .linear_damping(UNIVERSAL_DRAG)
            .angular_damping(UNIVERSAL_DRAG)
            .ccd_enabled(true)
            .build();
        let body_handle = self.bodies.insert(body);
        // Sable's bodies never sleep: the air acts on them every tick.
        if let Some(body) = self.bodies.get_mut(body_handle) {
            *body.activation_mut() = RigidBodyActivation::cannot_sleep();
        }

        self.sublevels.push(SubLevel {
            id,
            body: body_handle,
            colliders: Vec::new(),
            content: None,
            pivot_offset: [0.0; 3],
            surroundings: None,
            surroundings_pending: None,
            refresh: false,
            persistent: Vec::new(),
            alignment: None,
            hold: None,
            hold_joint: None,
            last_pose: (Isometry::identity(), false),
            throttle: 1.0,
            active: false,
        });
        self.index_of_id.insert(id, self.sublevels.len() - 1);
        id
    }

    /// Removes a sub-level's body and its surroundings.
    pub fn remove(&mut self, id: u32) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.clear_surroundings(index);
        self.index_of_id.remove(&id);
        let sublevel = self.sublevels.swap_remove(index);
        // The last record moved into the removed one's place.
        if let Some(moved) = self.sublevels.get(index) {
            self.index_of_id.insert(moved.id, index);
        }
        self.bodies.remove(
            sublevel.body,
            &mut self.islands,
            &mut self.colliders,
            &mut self.impulse_joints,
            &mut self.multibody_joints,
            true,
        );
        true
    }

    /// Gives sub-level `id` its content: the body takes the mass and shape
    /// of the blocks, and their balloons, thrusters and lift surfaces start
    /// acting on it once its surroundings arrive.
    pub fn set_content(&mut self, id: u32, content: Content) -> bool {
        let Some(index) = self.sublevels.iter().position(|s| s.id == id) else {
            return false;
        };
        for collider in self.sublevels[index].colliders.drain(..) {
            self.colliders
                .remove(collider, &mut self.islands, &mut self.bodies, true);
        }
        // The surroundings were sized for the old footprint.
        self.clear_surroundings(index);
        self.sublevels[index].surroundings_pending = None;
        self.sublevels[index].active = false;

        let pivot_offset = content.pivot_offset;
        let previous = self.sublevels[index].content.take();
        let mut analysed = content.analyse();
        if let Some(previous) = &previous {
            analysed.inherit(previous);
        }
        let body = self.sublevels[index].body;
        let mut colliders = Vec::with_capacity(analysed.boxes.len());
        for (index_of_box, boxed) in analysed.boxes.iter().enumerate() {
            let collider = ColliderBuilder::cuboid(
                boxed.half_extents[0],
                boxed.half_extents[1],
                boxed.half_extents[2],
            )
            .translation(vector![boxed.centre[0], boxed.centre[1], boxed.centre[2]])
            .mass(boxed.mass)
            .friction(self.content_friction_factor * boxed.material.friction)
            .friction_combine_rule(CoefficientCombineRule::Multiply)
            .restitution(boxed.material.restitution)
            .restitution_combine_rule(CoefficientCombineRule::Max)
            .collision_groups(content_groups())
            .active_events(ActiveEvents::CONTACT_FORCE_EVENTS)
            .contact_force_event_threshold(0.0)
            .user_data(
                Tag::Content {
                    sublevel: id,
                    index: index_of_box as u32,
                }
                .encode(),
            )
            .build();
            let handle = self
                .colliders
                .insert_with_parent(collider, body, &mut self.bodies);
            colliders.push(handle);
        }
        // Keep the mass current before the next step; the air forces read
        // it against the body's weight.
        if let Some(body) = self.bodies.get_mut(body) {
            body.recompute_mass_properties_from_colliders(&self.colliders);
        }
        let sublevel = &mut self.sublevels[index];
        sublevel.colliders = colliders;
        sublevel.pivot_offset = pivot_offset;
        sublevel.content = Some(analysed);
        self.activate(index);
        true
    }

    /// Sub-levels whose surroundings are missing or no longer reach around
    /// their blocks, with the region the host should sample for each. The
    /// host answers each with [`Self::set_surroundings`] or
    /// [`Self::cancel_surroundings`].
    pub fn take_surroundings_requests(&mut self) -> Vec<(u32, SurroundingsRequest)> {
        let mut requests = Vec::new();
        for sublevel in &mut self.sublevels {
            let Some(analysed) = &sublevel.content else {
                continue;
            };
            let Some(body) = self.bodies.get(sublevel.body) else {
                continue;
            };
            // A turned body sweeps a ball around its pivot: it asks for the
            // world the whole turn can reach, once.
            let blocks = if matches!(sublevel.hold, Some(Hold::Spun { .. })) {
                swept_bounds(body, analysed, sublevel.pivot_offset)
            } else {
                world_bounds(body, analysed, sublevel.pivot_offset)
            };
            let left_behind = sublevel.surroundings.as_ref().is_none_or(|surroundings| {
                let region = surroundings.region;
                (0..3).any(|axis| {
                    blocks.0[axis] < region.min[axis] as f32 + SURROUNDINGS_REFRESH
                        || blocks.1[axis] > region.max[axis] as f32 + 1.0 - SURROUNDINGS_REFRESH
                })
            });
            if sublevel.surroundings_pending.is_some() {
                // Past the inner half of what it was given, a body runs off
                // the edge of that world: it waits where it is until the
                // sample arrives. Its colliders stay, so nothing falls
                // through it meanwhile.
                if left_behind && let Some(body) = self.bodies.get_mut(sublevel.body) {
                    body.set_body_type(RigidBodyType::KinematicPositionBased, true);
                }
                continue;
            }
            if !left_behind && !sublevel.refresh {
                continue;
            }
            let request = SurroundingsRequest {
                min: expand_bounds(body, blocks, -1.0),
                max: expand_bounds(body, blocks, 1.0),
            }
            .aligned();
            sublevel.surroundings_pending = Some(request);
            // A sample taken from here on sees every change so far; one
            // during its wait sets the flag again.
            sublevel.refresh = false;
            requests.push((sublevel.id, request));
        }
        requests
    }

    /// Notes that the world block at `pos` changed. A sub-level whose
    /// surroundings cover it asks for them again; the old ones stay until
    /// the new sample arrives.
    pub fn note_edit(&mut self, pos: [i32; 3]) {
        for sublevel in &mut self.sublevels {
            if sublevel.surroundings.as_ref().is_some_and(|surroundings| {
                (0..3).all(|axis| {
                    pos[axis] >= surroundings.region.min[axis]
                        && pos[axis] <= surroundings.region.max[axis]
                })
            }) {
                sublevel.refresh = true;
            }
        }
    }

    /// Delivers the sampled world for a pending request: `voxels` are the
    /// blocks of the region, counted from the request's `min`, and become
    /// the static ground and walls the sub-level collides with. The cells
    /// of the region are shared with every other sub-level whose
    /// surroundings cover them: a cell stands as it was built until a
    /// sample shows it changed, which rebuilds it for everyone. A delivery
    /// that answers no pending request is dropped.
    pub fn set_surroundings(
        &mut self,
        id: u32,
        request: SurroundingsRequest,
        voxels: &[Voxel],
    ) -> bool {
        let Some(index) = self.sublevels.iter().position(|s| s.id == id) else {
            return false;
        };
        if self.sublevels[index].surroundings_pending != Some(request) {
            return false;
        }
        self.sublevels[index].surroundings_pending = None;
        self.clear_surroundings(index);

        let mut liquids: HashSet<[i32; 3]> = HashSet::default();
        let mut sampled: HashMap<[i32; 3], Vec<Voxel>> = HashMap::default();
        for voxel in voxels {
            let world = [
                request.min[0] + voxel.position[0],
                request.min[1] + voxel.position[1],
                request.min[2] + voxel.position[2],
            ];
            if voxel.liquid {
                liquids.insert(world);
            }
            let cell = SurroundingsRequest::cell_of(world);
            let mut voxel = voxel.clone();
            voxel.position = [world[0] - cell[0], world[1] - cell[1], world[2] - cell[2]];
            sampled.entry(cell).or_default().push(voxel);
        }
        let cells: Vec<[i32; 3]> = request.cells().collect();
        for cell in &cells {
            let voxels = sampled.remove(cell).unwrap_or_default();
            let signature = static_signature(&voxels);
            let Some(shared) = self.static_cells.get_mut(cell) else {
                let colliders = self.insert_static_boxes(&voxels, *cell);
                self.static_cells.insert(
                    *cell,
                    StaticCell {
                        colliders,
                        users: 1,
                        signature,
                    },
                );
                continue;
            };
            shared.users += 1;
            if shared.signature != signature {
                for collider in shared.colliders.drain(..) {
                    self.colliders
                        .remove(collider, &mut self.islands, &mut self.bodies, false);
                }
                let colliders = self.insert_static_boxes(&voxels, *cell);
                if let Some(shared) = self.static_cells.get_mut(cell) {
                    shared.colliders = colliders;
                    shared.signature = signature;
                }
            }
        }
        self.sublevels[index].surroundings = Some(Surroundings {
            region: request,
            cells,
            liquids,
        });
        // Set going again, if it had to wait past the edge of the old ones;
        // a body being turned about its pivot stays where the turn keeps it.
        let spun = matches!(self.sublevels[index].hold, Some(Hold::Spun { .. }));
        if let Some(body) = self.bodies.get_mut(self.sublevels[index].body)
            && !spun
        {
            body.set_body_type(RigidBodyType::Dynamic, true);
        }
        self.activate(index);
        true
    }

    /// The colliders of a cell of the static world, from its blocks counted
    /// from the cell's corner.
    fn insert_static_boxes(&mut self, voxels: &[Voxel], cell: [i32; 3]) -> Vec<ColliderHandle> {
        let origin = [cell[0] as f32, cell[1] as f32, cell[2] as f32];
        voxel::collision_boxes(voxels, origin)
            .into_iter()
            .enumerate()
            .map(|(index_of_box, boxed)| {
                let collider = ColliderBuilder::cuboid(
                    boxed.half_extents[0],
                    boxed.half_extents[1],
                    boxed.half_extents[2],
                )
                .translation(vector![boxed.centre[0], boxed.centre[1], boxed.centre[2]])
                .friction(self.static_friction_factor * boxed.material.friction)
                .friction_combine_rule(CoefficientCombineRule::Multiply)
                .restitution(boxed.material.restitution)
                .restitution_combine_rule(CoefficientCombineRule::Max)
                .collision_groups(static_groups())
                // A shared cell belongs to no sub-level in particular.
                .user_data(
                    Tag::Static {
                        sublevel: 0,
                        index: index_of_box as u32,
                    }
                    .encode(),
                )
                .build();
                self.colliders.insert(collider)
            })
            .collect()
    }

    /// Notes that the host will not answer a sub-level's pending request,
    /// so it can be asked again.
    pub fn cancel_surroundings(&mut self, id: u32) {
        if let Some(sublevel) = self.sublevels.iter_mut().find(|s| s.id == id) {
            sublevel.surroundings_pending = None;
        }
    }

    fn clear_surroundings(&mut self, index: usize) {
        let Some(surroundings) = self.sublevels[index].surroundings.take() else {
            return;
        };
        for cell in surroundings.cells {
            let Some(shared) = self.static_cells.get_mut(&cell) else {
                continue;
            };
            shared.users = shared.users.saturating_sub(1);
            if shared.users == 0 {
                for collider in shared.colliders.drain(..) {
                    self.colliders
                        .remove(collider, &mut self.islands, &mut self.bodies, false);
                }
                self.static_cells.remove(&cell);
            }
        }
    }

    /// Lets gravity and the air act on a sub-level once it has both its
    /// content and a world to stand on.
    fn activate(&mut self, index: usize) {
        let sublevel = &self.sublevels[index];
        if sublevel.active || sublevel.content.is_none() || sublevel.surroundings.is_none() {
            return;
        }
        let Some(body) = self.bodies.get_mut(sublevel.body) else {
            return;
        };
        body.set_gravity_scale(1.0, true);
        body.wake_up(true);
        self.sublevels[index].active = true;
    }

    /// Changes a body's velocity by `delta`, in blocks per second.
    pub fn apply_velocity_change(&mut self, id: u32, delta: [f32; 3]) -> bool {
        let Some(sublevel) = self.sublevels.iter().find(|s| s.id == id) else {
            return false;
        };
        let Some(body) = self.bodies.get_mut(sublevel.body) else {
            return false;
        };
        let delta: Vector<f32> = delta.into();
        let impulse = body.mass() * delta;
        body.apply_impulse(impulse, true);
        true
    }

    /// Starts or stops steering sub-level `id` to `alignment`: turned to
    /// the orientation and brought onto the blocks, a little every substep,
    /// until it is cleared.
    pub fn set_alignment(&mut self, id: u32, alignment: Option<Alignment>) -> bool {
        let Some(sublevel) = self.sublevels.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        sublevel.alignment = alignment;
        true
    }

    /// How far sub-level `id` still is from its alignment: the angle to
    /// the orientation in radians, and the distance to the nearest place
    /// the pivot may rest, in blocks.
    #[must_use]
    pub fn alignment_error(&self, id: u32) -> Option<(f32, f32)> {
        let sublevel = self.sublevels.iter().find(|s| s.id == id)?;
        let alignment = sublevel.alignment?;
        let body = self.bodies.get(sublevel.body)?;
        let [x, y, z, w] = alignment.orientation;
        let target = rapier3d::na::UnitQuaternion::new_normalize(Quaternion::new(w, x, y, z));
        let angle = body.rotation().angle_to(&target);
        let position = body.translation();
        let distance = (0..3)
            .map(|axis| (position[axis] - alignment.offset[axis]).rem_euclid(1.0))
            .map(|offset| offset.min(1.0 - offset))
            .fold(0.0f32, f32::max);
        Some((angle, distance))
    }

    /// Places sub-level `id`'s body at `position` with `rotation`.
    pub fn set_body_pose(&mut self, id: u32, position: [f64; 3], rotation: [f32; 4]) -> bool {
        let Some(body) = self
            .body_of(id)
            .and_then(|handle| self.bodies.get_mut(handle))
        else {
            return false;
        };
        let rotation = Quaternion::new(rotation[3], rotation[0], rotation[1], rotation[2]);
        body.set_position(
            Isometry::from_parts(
                rapier3d::na::Translation::from(Vector3::new(
                    position[0] as f32,
                    position[1] as f32,
                    position[2] as f32,
                )),
                rapier3d::na::UnitQuaternion::new_normalize(rotation),
            ),
            true,
        );
        true
    }

    /// Sub-level `to` takes up the motion of sub-level `from` at the
    /// place they share, as a piece split off from a sub-level does: the
    /// velocity at its centre of mass, and the spin.
    pub fn inherit_velocity(&mut self, from: u32, to: u32) -> bool {
        let (Some(source), Some(target)) = (self.body_of(from), self.body_of(to)) else {
            return false;
        };
        let Some(motion) = self.bodies.get(source).and_then(|source| {
            let target = self.bodies.get(target)?;
            Some((
                *source.linvel(),
                *source.angvel(),
                target.center_of_mass() - source.center_of_mass(),
            ))
        }) else {
            return false;
        };
        let Some(target) = self.bodies.get_mut(target) else {
            return false;
        };
        target.set_linvel(motion.0 + motion.1.cross(&motion.2), true);
        target.set_angvel(motion.1, true);
        true
    }

    /// The body's place in the world, which the pose reports.
    #[must_use]
    pub fn pivot_of(&self, id: u32) -> Option<[f32; 3]> {
        let sublevel = self.sublevels.iter().find(|s| s.id == id)?;
        self.bodies
            .get(sublevel.body)
            .map(|body| (*body.translation()).into())
    }

    /// How readily a push at the world `point` along `direction` moves
    /// sub-level `id`: Sable's `getInverseNormalMass`, the inverse of the
    /// mass a punch along that line meets.
    #[must_use]
    pub fn inverse_normal_mass(
        &self,
        id: u32,
        point: [f32; 3],
        direction: [f32; 3],
    ) -> Option<f32> {
        let sublevel = self.sublevels.iter().find(|s| s.id == id)?;
        let body = self.bodies.get(sublevel.body)?;
        let normal = Vector3::from(direction).try_normalize(1.0e-6)?;
        let lever = (Point::from(point) - body.center_of_mass()).cross(&normal);
        let mprops = &body.mass_properties().local_mprops;
        let inverse = local_inverse_inertia(mprops);
        let rotation = *body.rotation().to_rotation_matrix().matrix();
        let inverse_world = rotation * inverse * rotation.transpose();
        Some(lever.dot(&(inverse_world * lever)) + mprops.inv_mass)
    }

    /// World-space linear velocity of a point attached to sub-level `id`, in
    /// blocks per second (`v + ω × r`).
    #[must_use]
    pub fn velocity_at_point(&self, id: u32, point: [f32; 3]) -> Option<[f32; 3]> {
        let sublevel = self.sublevels.iter().find(|s| s.id == id)?;
        let body = self.bodies.get(sublevel.body)?;
        Some(body.velocity_at_point(&Point::from(point)).into())
    }

    /// Locks sub-level `id` in place where it stands, or lets it go when
    /// it is locked: Simulated's `toggleLock`. Whether it is locked now;
    /// `None` for no such sub-level.
    pub fn toggle_lock(&mut self, id: u32) -> Option<bool> {
        let index = self.sublevels.iter().position(|s| s.id == id)?;
        if self.sublevels[index].hold == Some(Hold::Locked) {
            self.let_go(index);
            Some(false)
        } else {
            self.lock(index);
            Some(true)
        }
    }

    /// Whether sub-level `id` is locked in place.
    #[must_use]
    pub fn is_locked(&self, id: u32) -> bool {
        self.sublevels
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|s| s.hold == Some(Hold::Locked))
    }

    /// Lets sub-level `id` go, locked or dragged as it was.
    pub fn let_go_id(&mut self, id: u32) -> bool {
        let Some(index) = self
            .sublevels
            .iter()
            .position(|s| s.id == id && s.hold.is_some())
        else {
            return false;
        };
        self.let_go(index);
        true
    }

    /// Ends the drag of sub-level `id`, as Simulated's `DragSession` ends:
    /// the staff's constraint goes and the body keeps the motion it has,
    /// while a lock put on since stays.
    pub fn end_drag(&mut self, id: u32) -> bool {
        let Some(index) = self
            .sublevels
            .iter()
            .position(|s| s.id == id && matches!(s.hold, Some(Hold::Dragged { .. })))
        else {
            return false;
        };
        self.let_go(index);
        true
    }

    /// What the staff does to every sub-level, with the sub-level's id.
    pub fn holds(&self) -> impl Iterator<Item = (u32, Hold)> + '_ {
        self.sublevels.iter().filter_map(|s| Some((s.id, s.hold?)))
    }

    fn lock(&mut self, index: usize) {
        self.let_go(index);
        let body_handle = self.sublevels[index].body;
        let Some(body) = self.bodies.get(body_handle) else {
            return;
        };
        // Held where it stands: the joint's frames coincide only at this pose.
        let joint = FixedJointBuilder::new()
            .local_frame1(*body.position())
            .local_frame2(Isometry::identity());
        let handle = self
            .impulse_joints
            .insert(self.ground, body_handle, joint, true);
        let sublevel = &mut self.sublevels[index];
        sublevel.hold = Some(Hold::Locked);
        sublevel.hold_joint = Some(handle);
    }

    fn let_go(&mut self, index: usize) {
        let sublevel = &mut self.sublevels[index];
        let spun = matches!(sublevel.hold, Some(Hold::Spun { .. }));
        sublevel.hold = None;
        if let Some(joint) = sublevel.hold_joint.take() {
            self.impulse_joints.remove(joint, false);
        }
        // A turned body was held by nothing but its pivot: let go, it is a
        // free body again, unless it is still waiting for the world around it.
        if spun
            && sublevel.surroundings_pending.is_none()
            && let Some(body) = self.bodies.get_mut(sublevel.body)
        {
            body.set_body_type(RigidBodyType::Dynamic, true);
        }
    }

    /// Turns sub-level `id` about the world `axis` through its pivot, at
    /// `speed` radians per second, from the orientation it has now, as a
    /// Create bearing turns its contraption (see [`Hold::Spun`]). Any other
    /// hold gives way.
    pub fn spin(&mut self, id: u32, axis: [f32; 3], speed: f32) -> bool {
        let Some(axis) = Unit::try_new(Vector3::from(axis), 1.0e-6) else {
            return false;
        };
        let Some(index) = self.sublevels.iter().position(|s| s.id == id) else {
            return false;
        };
        self.let_go(index);
        let body_handle = self.sublevels[index].body;
        let Some(body) = self.bodies.get_mut(body_handle) else {
            return false;
        };
        let initial = *body.rotation();
        // Driven by its pose alone, it turns whatever it meets aside.
        body.set_body_type(RigidBodyType::KinematicPositionBased, true);
        self.sublevels[index].hold = Some(Hold::Spun {
            axis,
            angle: 0.0,
            speed,
            initial,
        });
        true
    }

    /// How fast sub-level `id` is turned about its pivot, in radians per
    /// second; false when it is not being turned.
    pub fn set_spin_speed(&mut self, id: u32, speed: f32) -> bool {
        let Some(sublevel) = self.sublevels.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        match sublevel.hold.as_mut() {
            Some(Hold::Spun { speed: at, .. }) => *at = speed,
            _ => return false,
        }
        true
    }

    /// How sub-level `id` is being turned; `None` when it is not.
    #[must_use]
    pub fn spin_of(&self, id: u32) -> Option<Spin> {
        self.sublevels
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| match s.hold {
                Some(Hold::Spun {
                    axis, angle, speed, ..
                }) => Some(Spin {
                    axis: axis.into_inner().into(),
                    angle,
                    speed,
                }),
                _ => None,
            })
    }

    /// Drags sub-level `id`: the point `anchor` of its content, in the
    /// body's own coordinates, is pulled to `goal` in the world while the
    /// body is turned to `orientation`, a quaternion `(x, y, z, w)`, as
    /// Simulated's `drag`. A lock gives way.
    pub fn drag(
        &mut self,
        id: u32,
        anchor: [f32; 3],
        goal: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        let Some(index) = self.sublevels.iter().position(|s| s.id == id) else {
            return false;
        };
        self.let_go(index);
        self.sublevels[index].hold = Some(Hold::Dragged {
            anchor: anchor.into(),
            goal: goal.into(),
            orientation: Quaternion::new(
                orientation[3],
                orientation[0],
                orientation[1],
                orientation[2],
            ),
        });
        true
    }

    /// Where the staff drags sub-level `id`'s anchor to now.
    pub fn set_drag_goal(&mut self, id: u32, goal: [f32; 3]) -> bool {
        let goal = goal.into();
        let Some(sublevel) = self.sublevels.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        match sublevel.hold.as_mut() {
            Some(Hold::Dragged { goal: at, .. }) => *at = goal,
            _ => return false,
        }
        true
    }

    /// Replaces the pulls on the sub-levels, which last until the next
    /// call: a handle's, as Simulated's `HandleConstraint` sets them every
    /// physics tick. A pull on a sub-level that is not carrying anything
    /// yet goes.
    pub fn set_pulls(&mut self, pulls: &[Pull]) {
        for joint in self.pulls.drain(..) {
            self.impulse_joints.remove(joint, false);
        }
        for pull in pulls {
            let Some(sublevel) = self
                .sublevels
                .iter()
                .find(|sublevel| sublevel.id == pull.sublevel && sublevel.active)
            else {
                continue;
            };
            let [x, y, z] = pull.anchor;
            let joint = GenericJointBuilder::new(JointAxesMask::empty())
                .local_frame1(Isometry::translation(
                    pull.goal[0],
                    pull.goal[1],
                    pull.goal[2],
                ))
                .local_frame2(Isometry::translation(x, y, z))
                .build();
            let handle = self
                .impulse_joints
                .insert(self.ground, sublevel.body, joint, true);
            self.pulls.push(handle);
            let Some(joint) = self.impulse_joints.get_mut(handle, false) else {
                continue;
            };
            for axis in [JointAxis::LinX, JointAxis::LinY, JointAxis::LinZ] {
                joint
                    .data
                    .set_motor_position(axis, 0.0, PULL_STIFFNESS, PULL_DAMPING);
                joint.data.set_motor_max_force(axis, PULL_MAX_FORCE);
            }
            for axis in [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ] {
                // No spring towards any turn: only turning is damped.
                joint
                    .data
                    .set_motor_position(axis, 0.0, 0.0, PULL_ANGULAR_DAMPING);
                joint.data.set_motor_max_force(axis, PULL_MAX_FORCE);
            }
        }
    }

    /// Replaces the springs between sub-levels, and between a sub-level and
    /// the world, which last until the next call. Each one's
    /// [`Spring::snapping_time`] grows by the step while it is stretched
    /// past its snapping distance and starts over otherwise; the step
    /// reports them all.
    pub fn set_springs(&mut self, springs: &[Spring]) {
        self.springs.clear();
        self.snapping.clear();
        for spring in springs {
            self.springs.push(*spring);
            self.snapping.push(spring.snapping_time);
        }
    }

    /// Replaces the merging glues' constraints between two sub-levels, which
    /// last until the next call: `MergingGlueBlockEntity.sable$physicsTick`
    /// adds its constraint afresh every physics tick, with the frames the
    /// glue has drawn so far. Sable's is a fixed constraint on a stiff
    /// spring; here motors on every axis spring the frames together, and
    /// the two sub-levels do not collide while the glue draws them in.
    pub fn set_merges(&mut self, merges: &[Merge]) {
        for joint in self.merges.drain(..) {
            self.impulse_joints.remove(joint, false);
        }
        for merge in merges {
            if let Some(handle) = self.pin(
                Some(merge.controller),
                Some(merge.partner),
                merge.seat,
                merge.turn,
                merge.glue,
            ) {
                self.merges.push(handle);
            }
        }
    }

    /// Replaces the docked connector pairs' constraints, which last until
    /// the next call: `DockingConnectorPair.dock` adds its constraint anew
    /// with the frames the lock has smoothed so far, the same spring of
    /// motors as the merging glue's. Either craft may be the world.
    pub fn set_docks(&mut self, docks: &[Dock]) {
        for joint in self.docks.drain(..) {
            self.impulse_joints.remove(joint, false);
        }
        for dock in docks {
            if let Some(handle) = self.pin(dock.base, dock.plate, dock.seat, dock.turn, dock.glue) {
                self.docks.push(handle);
            }
        }
    }

    /// Springs the body of `plate` to the body of `base`, each the ground
    /// when `None`, so that the point `seat` of the base's frame, turned by
    /// `turn`, meets the point `glue` of the plate's: Sable's fixed
    /// constraint on a stiff spring, as the merging glue and the docking
    /// connectors set it, with the two not colliding while it holds.
    /// `None` when both are the ground.
    fn pin(
        &mut self,
        base: Option<u32>,
        plate: Option<u32>,
        seat: [f32; 3],
        turn: [f32; 4],
        glue: [f32; 3],
    ) -> Option<ImpulseJointHandle> {
        let base_body = base.and_then(|id| self.body_of(id)).unwrap_or(self.ground);
        let plate_body = plate.and_then(|id| self.body_of(id)).unwrap_or(self.ground);
        let mass_of = |id: u32| {
            self.body_of(id)
                .and_then(|body| self.bodies.get(body))
                .map(RigidBody::mass)
        };
        let (base_mass, plate_mass) = (base.and_then(mass_of), plate.and_then(mass_of));
        // The mass the spring works against: both where both move, and
        // only the one that moves otherwise.
        let max_force = match (base_mass, plate_mass) {
            (Some(m1), Some(m2)) => MERGE_MAX_ACCELERATION * m1 * m2 / (m1 + m2).max(1.0e-6),
            (Some(mass), None) | (None, Some(mass)) => MERGE_MAX_ACCELERATION * mass,
            (None, None) => return None,
        };
        let [x, y, z, w] = turn;
        let mut joint = GenericJointBuilder::new(JointAxesMask::empty())
            .contacts_enabled(false)
            .local_frame1(Isometry::from_parts(
                Translation::new(seat[0], seat[1], seat[2]),
                UnitQuaternion::new_normalize(Quaternion::new(w, x, y, z)),
            ))
            .local_frame2(Isometry::translation(glue[0], glue[1], glue[2]))
            .build();
        for axis in [JointAxis::LinX, JointAxis::LinY, JointAxis::LinZ] {
            joint.set_motor_position(axis, 0.0, MERGE_STIFFNESS, MERGE_DAMPING);
            joint.set_motor_max_force(axis, max_force);
        }
        for axis in [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ] {
            joint.set_motor_position(axis, 0.0, MERGE_TURN_STIFFNESS, MERGE_TURN_DAMPING);
            joint.set_motor_max_force(axis, max_force);
        }
        Some(
            self.impulse_joints
                .insert(base_body, plate_body, joint, true),
        )
    }

    /// Replaces the docking connector pairs, which last until the next call:
    /// every pair of extended connectors facing each other within reach,
    /// whether docked or not; the docked ones have no force left to give,
    /// since their constraint holds them.
    pub fn set_dock_pairs(&mut self, pairs: &[DockPair]) {
        self.dock_pairs.clear();
        self.dock_pairs.extend_from_slice(pairs);
    }

    /// Replaces the swivel bearings' hinges, which last until the next
    /// call: `SwivelBearingBlockEntity.attachConstraints`'s rotary
    /// constraint, with `updateServoCoefficients`'s motor. The base is the
    /// ground for a bearing in the world.
    pub fn set_swivels(&mut self, swivels: &[Swivel]) {
        for joint in self.swivels.drain(..) {
            self.impulse_joints.remove(joint, false);
        }
        for swivel in swivels {
            let Some(plate) = self.body_of(swivel.plate) else {
                continue;
            };
            let base = swivel
                .base
                .and_then(|id| self.body_of(id))
                .unwrap_or(self.ground);
            let mut joint = RevoluteJointBuilder::new(axis(swivel.axis))
                .local_anchor1(Point::from(swivel.anchor))
                .local_anchor2(Point::from(swivel.attach))
                .contacts_enabled(false)
                .build();
            joint.data.set_local_axis2(axis(swivel.plate_axis));
            // A revolute joint turns about its local x axis.
            joint.data.set_motor_position(
                JointAxis::AngX,
                swivel.goal,
                swivel.stiffness,
                swivel.damping,
            );
            let handle = self.impulse_joints.insert(base, plate, joint, true);
            self.swivels.push(handle);
        }
    }

    /// The mass of sub-level `id`'s content, as its body carries it.
    #[must_use]
    pub fn mass_of(&self, id: u32) -> Option<f32> {
        let body = self.body_of(id)?;
        self.bodies.get(body).map(RigidBody::mass)
    }

    /// One physics step of every spring, as `sable$physicsTick` runs them,
    /// in the order the host gave them.
    fn apply_springs(&mut self) {
        for index in 0..self.springs.len() {
            let spring = self.springs[index];
            let Some((forces, stretched)) = self.spring_forces(spring) else {
                continue;
            };
            self.snapping[index] = if stretched {
                self.snapping[index] + SUBSTEP_DT
            } else {
                0.0
            };
            self.apply_spring_side(spring.sublevel, forces.own);
            if let (SpringEnd::SubLevel { sublevel, .. }, Some(other)) =
                (spring.other, forces.other)
            {
                self.apply_spring_side(sublevel, other);
            }
        }
    }

    /// Replaces the magnet pairs, which every physics step then runs, in
    /// the order the host gave them.
    pub fn set_magnets(&mut self, magnets: &[MagnetPair]) {
        self.magnets.clear();
        self.magnets.extend_from_slice(magnets);
    }

    /// Replaces the propellers' pushes, which every physics step then
    /// applies, in the order the host gave them.
    pub fn set_thrusts(&mut self, thrusts: &[Thrust]) {
        self.thrusts.clear();
        self.thrusts.extend_from_slice(thrusts);
    }

    /// The air pressure at height `y`, as Sable's `DimensionPhysicsData
    /// .getAirPressure` gives it for the overworld.
    #[must_use]
    pub fn air_pressure_at(&self, y: f32) -> f32 {
        self.air.pressure(y)
    }

    /// One physics step of every propeller, as `applyForces` runs them:
    /// `applyAndRecordPointForce` at the propeller, an impulse over the step.
    /// The point is already in the world.
    fn apply_thrusts(&mut self) {
        for thrust in &self.thrusts {
            let Some(body) = self
                .body_of(thrust.sublevel)
                .and_then(|body| self.bodies.get_mut(body))
            else {
                continue;
            };
            body.apply_impulse_at_point(
                Vector::from(thrust.force) * SUBSTEP_DT,
                Point::from(thrust.point),
                true,
            );
        }
    }

    /// One physics step of every magnet pair, as `MagnetMap.physicsTick`
    /// runs them.
    fn apply_magnets(&mut self) {
        let mut pushes = Vec::new();
        for (pair, forces) in self
            .magnets
            .iter()
            .map(|pair| (pair.ends(), self.magnet_forces(*pair)))
            .chain(
                self.dock_pairs
                    .iter()
                    .map(|pair| (pair.ends(), self.dock_forces(*pair))),
            )
        {
            let Some([first, second]) = forces else {
                continue;
            };
            for (end, (force, torque)) in [(pair[0], first), (pair[1], second)] {
                let MagnetEnd::SubLevel {
                    sublevel, centre, ..
                } = end
                else {
                    continue;
                };
                pushes.push((sublevel, centre, force, torque));
            }
        }
        for (sublevel, own, force, torque) in pushes {
            self.apply_at(sublevel, own, force, torque);
        }
    }

    /// `applyAndRecordPointForce` at a point of sub-level `id`, in its own
    /// frame, then `applyLinearAndAngularImpulse` with the torque alone,
    /// both for one substep.
    fn apply_at(&mut self, id: u32, own: [f32; 3], force: Vector3<f32>, torque: Vector3<f32>) {
        let Some(body) = self.body_of(id).and_then(|body| self.bodies.get_mut(body)) else {
            return;
        };
        let at = body.position() * Point::from(own);
        body.apply_impulse_at_point(force * SUBSTEP_DT, at, true);
        body.apply_torque_impulse(torque * SUBSTEP_DT, true);
    }

    /// What a docking pair's step does to each of its ends:
    /// `DockingConnectorPair.applyForces` with its own force, torque and
    /// symmetric torque, its distance scales, and its damping.
    fn dock_forces(&self, pair: DockPair) -> Option<MagnetForces> {
        let first = self.magnet_end(pair.first)?;
        let second = self.magnet_end(pair.second)?;
        // Two connectors standing in the world have nothing to move.
        if first.body.is_none() && second.body.is_none() {
            return None;
        }
        let relative = first.at.coords - second.at.coords;
        // `canConnect`: less than four blocks apart, their moments opposed.
        if relative.magnitude_squared() >= DOCKING_RANGE * DOCKING_RANGE
            || first.moment.dot(&second.moment) >= 0.0
        {
            return None;
        }
        let distance = relative.magnitude();
        let fighting = prevent_pair_fighting(distance, pair.closest);
        let force_scale = 4.0 * fighting / (1.0 + (distance - 0.25).max(0.0)).powi(4);
        let torque_scale = fighting / (1.0 + (distance - 0.5).max(0.0)).powi(2);

        let (m1, m2) = (first.moment, second.moment);
        // `getForce`: a dipole's pull, the way the moments lean on each
        // other, and a term along the way between them.
        let mut force = m2 * (-0.5 * m1.dot(&relative))
            + m1 * (-0.5 * m2.dot(&relative))
            + relative * m1.dot(&m2)
            + relative
                * (3.0 * m1.dot(&relative) * m2.dot(&relative)
                    / (relative.magnitude_squared() + 1.0e-12));
        force *= force_scale / 3.0;
        // `getTorque` for each end: the other's moment across its own.
        let torque1 = m2.cross(&m1) * torque_scale;
        let torque2 = m1.cross(&m2) * torque_scale;
        // The turn back to the nearest half turn: the error turned against its
        // own way, so that the pair closes it.
        let mut symmetric =
            Self::orientation_difference(&first, &second, &pair.facing) * -torque_scale;

        // Clamping: each limit reads as an acceleration, against the mass
        // both ends put up along the way the pair pulls and turns.
        let mut torque1_total = torque1 + symmetric;
        let mut torque2_total = torque2 - symmetric;
        symmetric = torque1_total - torque2_total;
        let acceleration =
            force * (first.inverse_normal_mass(&force) + second.inverse_normal_mass(&force));
        // The turn each end is given, the force working at its magnet's
        // lever included: Sable reads only the symmetric torque here, which
        // leaves a light craft to be set spinning by the lever alone.
        let turn1 = torque1_total + first.lever(&first.at).cross(&force);
        let turn2 = torque2_total + second.lever(&second.at).cross(&(-force));
        let angular = turn1 * first.inverse_rotational_mass(&turn1)
            + turn2 * second.inverse_rotational_mass(&turn2);
        let linear_kept = limit_scale(acceleration.magnitude(), MAGNET_LINEAR_LIMIT);
        let angular_kept = limit_scale(angular.magnitude(), MAGNET_ANGULAR_LIMIT);
        let mixed = linear_kept.min(angular_kept);
        force *= mixed;
        torque1_total *= mixed;
        torque2_total *= mixed;
        symmetric *= mixed;

        // Damping by the relative motion of the ends, as a pair that
        // attracts settles: `dampForce` and `dampTorque`, each by its own
        // clamping scale and its own distance scale.
        let s = -m1.dot(&m2);
        let relative_velocity = second.velocity_at(&second.at) - first.velocity_at(&first.at);
        let linear_inverse = first.inverse_normal_mass(&relative_velocity)
            + second.inverse_normal_mass(&relative_velocity);
        let m = 1.0 / linear_inverse;
        let force_damping = s * linear_kept * force_scale;
        if m * force_damping > 0.0 && linear_inverse > 0.0 {
            // Damped as a critically damped spring would be, by the mass
            // both ends put up; and never by more than a step can take,
            // which a light craft's coefficient would ask for and overshoot.
            let coefficient = (2.0 * DOCKING_DAMPING * (m * force_damping).sqrt())
                .min(1.0 / (linear_inverse * SUBSTEP_DT));
            force += relative_velocity * coefficient;
        }
        // The turn is damped along the symmetric torque, by the mass the
        // ends put up along its way: read along the unit vector, as the
        // reading does not depend on how long the torque is, and a
        // vanishing one has no way to read along at all.
        let way = symmetric.try_normalize(1.0e-6);
        let angular_inverse = way.map_or(0.0, |way| {
            first.inverse_rotational_mass(&way) + second.inverse_rotational_mass(&way)
        });
        let relative_turn = second.angular_velocity() - first.angular_velocity();
        let m = 1.0 / angular_inverse;
        let torque_damping = s * angular_kept * torque_scale;
        let damping_torque = if m * torque_damping > 0.0 && angular_inverse > 0.0 {
            let coefficient = (2.0 * DOCKING_DAMPING * (m * torque_damping).sqrt())
                .min(1.0 / (angular_inverse * SUBSTEP_DT));
            relative_turn * coefficient
        } else {
            Vector3::zeros()
        };
        torque1_total += damping_torque;
        torque2_total -= damping_torque;
        Some([(force, torque1_total), (-force, torque2_total)])
    }

    /// `getRelativeOrientationDifference`: how far the two connectors stand
    /// from any half turn of each other, as the small turn that would bring
    /// them there, in the world; the pair's symmetric torque.
    fn orientation_difference(
        first: &MagnetSpot,
        second: &MagnetSpot,
        facing: &[[f32; 4]; 2],
    ) -> Vector3<f32> {
        let orientation1 = first.orientation();
        let orientation2 = second.orientation();
        let facing1 = quaternion(facing[0]);
        let facing2 = quaternion(facing[1]);
        // How the second stands to the first, each on its own craft.
        let second_to_first = orientation1.inverse() * orientation2 * facing2;
        let relative = facing1 * second_to_first.inverse();
        let target = nearest_half_turn(relative);
        let residual = relative * target.inverse();
        orientation1.transform_vector(&(residual.as_vector().xyz() * 2.0))
    }

    /// What a pair's step does to each of its ends, as a force and a torque
    /// in the world; `None` when the pair is out of range, has nothing to
    /// move, or a sub-level of its ends is not carrying anything yet.
    fn magnet_forces(&self, pair: MagnetPair) -> Option<MagnetForces> {
        let first = self.magnet_end(pair.first)?;
        let second = self.magnet_end(pair.second)?;
        // Two magnets standing in the world have nothing to move.
        if first.body.is_none() && second.body.is_none() {
            return None;
        }
        let relative = first.at.coords - second.at.coords;
        if relative.magnitude_squared() >= MAGNET_RANGE * MAGNET_RANGE {
            return None;
        }
        let distance = relative.magnitude();
        let force = magnet_force(relative, first.moment, second.moment)
            * (distance_scale(distance, 4) / 2.0);
        let turn = |relative, moment, other| {
            magnet_torque(relative, moment, other, distance) * (distance_scale(distance, 2) / 6.0)
        };
        let first_torque = turn(relative, first.moment, second.moment);
        let second_torque = turn(-relative, second.moment, first.moment);
        // `symmetricTorque`: what the two torques fail to cancel, the way
        // the angular limit reads.
        let symmetric = first_torque - second_torque;
        // Each limit reads as an acceleration, against the mass both ends
        // put up along the way the pair pulls and turns.
        let acceleration =
            force * (first.inverse_normal_mass(&force) + second.inverse_normal_mass(&force));
        let angular = symmetric
            * (first.inverse_rotational_mass(&symmetric)
                + second.inverse_rotational_mass(&symmetric));
        let mixed = limit_scale(acceleration.magnitude(), MAGNET_LINEAR_LIMIT)
            .min(limit_scale(angular.magnitude(), MAGNET_ANGULAR_LIMIT));
        Some([
            (force * mixed, first_torque * mixed),
            (-force * mixed, second_torque * mixed),
        ])
    }

    /// Where a magnet's end is at the start of a step; `None` when its
    /// sub-level is not carrying anything yet.
    fn magnet_end(&self, end: MagnetEnd) -> Option<MagnetSpot> {
        match end {
            MagnetEnd::SubLevel {
                sublevel,
                centre,
                moment,
            } => {
                if !self.is_active(sublevel) {
                    return None;
                }
                let body = StepBody::of(self.bodies.get(self.body_of(sublevel)?)?);
                let at = body.pose * Point::from(centre);
                let moment = body.pose.rotation.transform_vector(&Vector3::from(moment));
                Some(MagnetSpot {
                    at,
                    own: centre,
                    body: Some(body),
                    moment,
                })
            }
            MagnetEnd::World { centre, moment } => Some(MagnetSpot {
                at: Point::from(centre),
                own: centre,
                body: None,
                moment: Vector3::from(moment),
            }),
        }
    }

    /// Gives sub-level `id` an impulse and an angular impulse, each in its
    /// own frame.
    fn apply_spring_side(&mut self, id: u32, (impulse, torque): (Vector3<f32>, Vector3<f32>)) {
        let Some(body) = self.body_of(id).and_then(|body| self.bodies.get_mut(body)) else {
            return;
        };
        let rotation = *body.rotation();
        body.apply_impulse(rotation.transform_vector(&impulse), true);
        body.apply_torque_impulse(rotation.transform_vector(&torque), true);
    }

    /// What the spring's step does to each end, and whether the spring is
    /// stretched past its snapping distance; `None` when a sub-level of
    /// either end is not carrying anything yet.
    fn spring_forces(&self, spring: Spring) -> Option<(SpringForces, bool)> {
        if !self.is_active(spring.sublevel) {
            return None;
        }
        let own = StepBody::of(self.bodies.get(self.body_of(spring.sublevel)?)?);
        let other = match spring.other {
            SpringEnd::SubLevel {
                sublevel, centre, ..
            } => {
                if !self.is_active(sublevel) {
                    return None;
                }
                Some((
                    StepBody::of(self.bodies.get(self.body_of(sublevel)?)?),
                    Point::from(centre),
                ))
            }
            SpringEnd::World { .. } => None,
        };
        Some(spring_forces(
            &own,
            other.as_ref().map(|(body, lever)| (body, *lever)),
            spring,
        ))
    }

    /// Whether sub-level `id` is carrying anything and has a world to
    /// stand on, so that it is simulated.
    fn is_active(&self, id: u32) -> bool {
        self.sublevels
            .iter()
            .any(|sublevel| sublevel.id == id && sublevel.active)
    }

    /// Re-ties every dragged sub-level for this substep.
    fn retie_dragged(&mut self) {
        for index in 0..self.sublevels.len() {
            if self.sublevels[index].active
                && matches!(self.sublevels[index].hold, Some(Hold::Dragged { .. }))
            {
                self.retie(index);
            }
        }
    }

    /// Re-ties a dragged sub-level for this substep, as Sable re-creates
    /// the constraint every physics tick. Only the staff's frame carries
    /// the orientation, so the angular motors turn the body into it, and
    /// the linear ones aim at the goal turned into that frame.
    fn retie(&mut self, index: usize) {
        let sublevel = &mut self.sublevels[index];
        let Hold::Dragged {
            anchor,
            goal,
            orientation,
        } = sublevel.hold.unwrap_or(Hold::Locked)
        else {
            return;
        };
        let (anchor, goal, orientation) = (anchor, goal, orientation);
        let body = sublevel.body;
        if let Some(joint) = sublevel.hold_joint.take() {
            self.impulse_joints.remove(joint, false);
        }
        let orientation = UnitQuaternion::new_normalize(orientation);
        let joint = GenericJointBuilder::new(JointAxesMask::empty())
            .local_frame1(Isometry::from_parts(Translation::identity(), orientation))
            .local_frame2(Isometry::from_parts(
                Translation::from(anchor),
                UnitQuaternion::identity(),
            ));
        let handle = self.impulse_joints.insert(self.ground, body, joint, true);
        self.sublevels[index].hold_joint = Some(handle);
        let Some(joint) = self.impulse_joints.get_mut(handle, false) else {
            return;
        };
        for axis in [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ] {
            joint.data.set_motor_position(
                axis,
                0.0,
                STAFF_ANGULAR_STIFFNESS,
                STAFF_ANGULAR_DAMPING,
            );
        }
        let local_goal = orientation.conjugate() * goal;
        for (axis, target) in [JointAxis::LinX, JointAxis::LinY, JointAxis::LinZ]
            .into_iter()
            .zip(local_goal.iter())
        {
            joint.data.set_motor_position(
                axis,
                *target,
                STAFF_LINEAR_STIFFNESS,
                STAFF_LINEAR_DAMPING,
            );
        }
    }

    /// One substep of every turned sub-level: on to the next angle.
    fn turn_spun(&mut self) {
        for index in 0..self.sublevels.len() {
            let Some(Hold::Spun {
                axis,
                angle,
                speed,
                initial,
            }) = self.sublevels[index].hold
            else {
                continue;
            };
            if !self.sublevels[index].active || speed == 0.0 {
                continue;
            }
            let Some(body) = self.bodies.get(self.sublevels[index].body) else {
                continue;
            };
            // Turned from where it stands, as the bearing's angle counts from
            // the pose the contraption was assembled in.
            let next = (angle + speed * SUBSTEP_DT).rem_euclid(std::f32::consts::TAU);
            let turn = UnitQuaternion::from_axis_angle(&axis, next);
            let pose = Isometry::from_parts(Translation::from(*body.translation()), turn * initial);
            if let Some(body) = self.bodies.get_mut(self.sublevels[index].body) {
                body.set_next_kinematic_position(pose);
            }
            self.sublevels[index].hold = Some(Hold::Spun {
                axis,
                angle: next,
                speed,
                initial,
            });
        }
    }

    /// Shoves sub-level `id` with an impulse at a world `point`, as a punch
    /// does.
    pub fn punch(&mut self, id: u32, point: [f32; 3], impulse: [f32; 3]) -> bool {
        let Some(sublevel) = self.sublevels.iter().find(|s| s.id == id) else {
            return false;
        };
        let Some(body) = self.bodies.get_mut(sublevel.body) else {
            return false;
        };
        body.apply_impulse_at_point(impulse.into(), Point::from(point), true);
        true
    }

    /// Scales how hard sub-level `id`'s propellers push, from 0 to 1 on top
    /// of their rpm; 1 by default.
    pub fn set_throttle(&mut self, id: u32, throttle: f32) -> bool {
        let Some(sublevel) = self.sublevels.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        sublevel.throttle = throttle.clamp(0.0, 1.0);
        true
    }

    /// What the heaters of sub-level `id` feed now, each by its cell:
    /// `Analysed::set_heater_outputs`.
    pub fn set_heater_outputs(&mut self, id: u32, outputs: &[([i32; 3], f32)]) -> bool {
        self.sublevels
            .iter_mut()
            .find(|s| s.id == id)
            .and_then(|s| s.content.as_mut())
            .is_some_and(|content| content.set_heater_outputs(outputs))
    }

    /// What a client is told of the balloon of sub-level `id` that holds
    /// `cell`.
    #[must_use]
    pub fn balloon_info_at(&self, id: u32, cell: [i32; 3]) -> Option<ClientBalloonInfo> {
        self.sublevels
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.content.as_ref())
            .and_then(|content| content.balloon_info_at(cell))
    }

    /// The envelope blocks the last edit took out of sub-level `id` beside
    /// gas, in grid coordinates, for the gusts they let out.
    pub fn take_leaks(&mut self, id: u32) -> Vec<([i32; 3], [i32; 3])> {
        self.sublevels
            .iter_mut()
            .find(|s| s.id == id)
            .and_then(|s| s.content.as_mut())
            .map_or_else(Vec::new, Analysed::take_leaks)
    }

    /// Gives the gas of `seeds`, by the cell each balloon fills from, to the
    /// balloons of sub-level `id`: one assembled out of the world keeps what
    /// it heated there.
    pub fn seed_gas(&mut self, id: u32, seeds: &[([i32; 3], f32)]) {
        if let Some(content) = self
            .sublevels
            .iter_mut()
            .find(|s| s.id == id)
            .and_then(|s| s.content.as_mut())
        {
            content.seed_gas(seeds);
        }
    }

    /// The gas of sub-level `id`'s balloons, by the cell each fills from,
    /// for the world they are placed back into.
    #[must_use]
    pub fn seeds(&self, id: u32) -> Vec<([i32; 3], f32)> {
        self.sublevels
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.content.as_ref())
            .map_or_else(Vec::new, Analysed::seeds)
    }

    /// What the air does to sub-level `id`, or `None` if it has no content.
    #[must_use]
    pub fn aero_info(&self, id: u32) -> Option<AeroInfo> {
        let sublevel = self.sublevels.iter().find(|s| s.id == id)?;
        let content = sublevel.content.as_ref()?;
        let body = self.bodies.get(sublevel.body)?;
        let pressure = self.air.pressure(body.translation().y);
        Some(AeroInfo {
            mass: body.mass(),
            active: sublevel.active,
            throttle: sublevel.throttle,
            balloons: content
                .balloons
                .iter()
                .map(|balloon| BalloonInfo {
                    capacity: balloon.capacity,
                    fill: balloon.fill,
                    lift: balloon.lift(pressure),
                })
                .collect(),
            thrusters: content.thrusters.len(),
            surfaces: content.surfaces.len(),
        })
    }

    /// Advances the simulation by one world tick.
    pub fn step(&mut self) -> Step {
        let air = self.air;
        for sublevel in &mut self.sublevels {
            if let Some(content) = sublevel.content.as_mut() {
                content.advance(TICK_DT);
            }
        }
        let mut recovered = Vec::new();
        for sublevel in &mut self.sublevels {
            if !sublevel.active {
                continue;
            }
            if let Some(body) = self.bodies.get(sublevel.body)
                && sane((*body.translation()).into())
            {
                sublevel.last_pose = (*body.position(), true);
            }
        }
        for _ in 0..SUBSTEPS {
            self.turn_spun();
            self.retie_dragged();
            for sublevel in &mut self.sublevels {
                if !sublevel.active {
                    continue;
                }
                let Some(body) = self.bodies.get_mut(sublevel.body) else {
                    continue;
                };
                let Some(content) = sublevel.content.as_ref() else {
                    continue;
                };
                // The liquids' work follows the body as it moves: a thin
                // raft held to one tick-old forces rocks itself apart.
                sublevel.persistent.clear();
                if let Some(liquids) = sublevel
                    .surroundings
                    .as_ref()
                    .map(|surroundings| &surroundings.liquids)
                {
                    sublevel.persistent = content.buoyancy(body, liquids);
                }
                aero::apply_forces(
                    body,
                    content,
                    &sublevel.persistent,
                    sublevel.throttle,
                    air,
                    SUBSTEP_DT,
                );
                if let Some(alignment) = sublevel.alignment {
                    steer_to_alignment(body, alignment);
                }
            }
            self.apply_springs();
            self.apply_magnets();
            self.apply_thrusts();
            self.note_entering_velocities();
            self.pipeline.step(
                &self.gravity,
                &self.integration,
                &mut self.islands,
                &mut self.broad_phase,
                &mut self.narrow_phase,
                &mut self.bodies,
                &mut self.colliders,
                &mut self.impulse_joints,
                &mut self.multibody_joints,
                &mut self.ccd_solver,
                None,
                &(),
                &self.impacts,
            );
            // Checked between the substeps: a body that just left the
            // numbers must not reach the next substep's broad phase, which
            // sizes its grid from the bodies' extents.
            for sublevel in &mut self.sublevels {
                let (pose, known) = sublevel.last_pose;
                let Some(body) = self.bodies.get_mut(sublevel.body) else {
                    continue;
                };
                let rotation = body.rotation();
                if sane((*body.translation()).into())
                    && sane((*body.linvel()).into())
                    && sane((*body.angvel()).into())
                    && rotation.coords.iter().all(|value| value.is_finite())
                {
                    continue;
                }
                body.set_position(pose, known);
                body.set_linvel(Vector::zeros(), known);
                body.set_angvel(Vector::zeros(), known);
                recovered.push(sublevel.id);
            }
        }
        Step {
            bodies: self.snapshots(),
            impacts: self.collect_impacts(),
            recovered,
            gone: self.past_height_limits(),
            snapping: self.snapping.clone(),
        }
    }

    /// What the bodies bring to the substep, for gauging the hits in it.
    fn note_entering_velocities(&mut self) {
        self.impacts.before.clear();
        for sublevel in &self.sublevels {
            if !sublevel.active {
                continue;
            }
            if let Some(body) = self.bodies.get(sublevel.body) {
                self.impacts
                    .before
                    .insert(sublevel.body, (*body.linvel(), *body.angvel()));
            }
        }
    }

    /// Sub-levels whose blocks left the heights Sable lets sub-levels exist
    /// at.
    fn past_height_limits(&self) -> Vec<u32> {
        let mut gone = Vec::new();
        for sublevel in &self.sublevels {
            let (Some(analysed), Some(body)) = (&sublevel.content, self.bodies.get(sublevel.body))
            else {
                continue;
            };
            let blocks = world_bounds(body, analysed, sublevel.pivot_offset);
            if blocks.0[1] < REMOVE_MIN_Y || blocks.1[1] > REMOVE_MAX_Y {
                gone.push(sublevel.id);
            }
        }
        gone
    }

    /// Turns the contacts of the tick into impacts of sub-level blocks
    /// against the world or other sub-levels.
    fn collect_impacts(&self) -> Vec<Impact> {
        let manifolds = std::mem::take(
            &mut *self
                .impacts
                .manifolds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let mut impacts = Vec::new();
        for manifold in manifolds {
            let Some(first) = self.colliders.get(manifold.first) else {
                continue;
            };
            let Some(second) = self.colliders.get(manifold.second) else {
                continue;
            };
            let (Some(tag_first), Some(tag_second)) =
                (Tag::decode(first.user_data), Tag::decode(second.user_data))
            else {
                continue;
            };
            let (content, other, side) = match (tag_first, tag_second) {
                (content @ Tag::Content { .. }, other) => (content, other, 0),
                (other, content @ Tag::Content { .. }) => (content, other, 1),
                (Tag::Static { .. }, Tag::Static { .. }) => continue,
            };
            let Tag::Content {
                sublevel,
                index: box_index,
            } = content
            else {
                continue;
            };
            // The manifold normal points out of the first collider; make it
            // point out of the sub-level's box.
            self.describe_impacts(sublevel, box_index, &manifold, side, other, &mut impacts);
            // Two sub-levels meeting hit each other.
            if let Tag::Content {
                sublevel: other,
                index: other_box,
            } = other
            {
                self.describe_impacts(other, other_box, &manifold, 1 - side, content, &mut impacts);
            }
        }
        impacts
    }

    fn body_of(&self, sublevel: u32) -> Option<RigidBodyHandle> {
        self.index_of(sublevel)
            .and_then(|index| self.sublevels.get(index))
            .map(|sublevel| sublevel.body)
    }

    fn index_of(&self, id: u32) -> Option<usize> {
        self.index_of_id.get(&id).copied()
    }

    /// The impacts of one contact manifold, one per block of the box
    /// `box_index` of sub-level `sublevel`'s, the `side`th collider of the
    /// pair, that met `other`: Sable collides block by block, and every
    /// block of the box on the face that touched within the contact patch
    /// touched too. The speed of a hit is how fast the two sides closed.
    fn describe_impacts(
        &self,
        sublevel: u32,
        box_index: u32,
        manifold: &RecordedManifold,
        side: usize,
        other: Tag,
        impacts: &mut Vec<Impact>,
    ) {
        let Some(sublevel) = self
            .index_of(sublevel)
            .and_then(|index| self.sublevels.get(index))
        else {
            return;
        };
        let Some(boxed) = sublevel
            .content
            .as_ref()
            .and_then(|content| content.boxes.get(box_index as usize))
        else {
            return;
        };
        let Some(body) = self.bodies.get(sublevel.body) else {
            return;
        };
        let (before_linear, before_angular) = manifold.velocities[side];
        // The manifold normal points out of the pair's first collider.
        let flip = if side == 0 { 1.0 } else { -1.0 };
        let outward: Vector<f32> = Vector::from(manifold.normal) * flip;
        // The other side's motion, when it is a sub-level as well.
        let other_body = match other {
            Tag::Content { sublevel, .. } => self.body_of(sublevel),
            Tag::Static { .. } => None,
        };
        let other_motion = other_body
            .filter(|handle| *handle != sublevel.body)
            .and_then(|handle| self.bodies.get(handle))
            .map(|other| (other.center_of_mass(), manifold.velocities[1 - side]));
        let other_mass = other_body
            .and_then(|handle| self.bodies.get(handle))
            .map_or(f32::INFINITY, RigidBody::mass);
        let mass = body.mass();
        let Some(patch) = contact_patch(
            boxed,
            body.position(),
            sublevel.pivot_offset.into(),
            manifold,
            outward,
        ) else {
            return;
        };

        let position = body.position();
        let pivot: Vector<f32> = sublevel.pivot_offset.into();
        let centre_of_mass = body.center_of_mass();
        for u in patch.first[0]..=patch.last[0] {
            for v in patch.first[1]..=patch.last[1] {
                let mut block = [0; 3];
                block[patch.axis] = patch.face_block;
                block[patch.tangents[0]] = u;
                block[patch.tangents[1]] = v;
                // The block's centre, brought onto the face.
                let mut local = [0.0; 3];
                for a in 0..3 {
                    local[a] = if a == patch.axis {
                        patch.face_offset
                    } else {
                        (block[a] as f32 + 0.5) - pivot[a]
                    };
                }
                let point = position * point![local[0], local[1], local[2]];
                let mut velocity = before_linear + before_angular.cross(&(point - centre_of_mass));
                if let Some((com, (linear, angular))) = other_motion {
                    velocity -= linear + angular.cross(&(point - com));
                }
                let speed = velocity.dot(&outward);
                if speed < IMPACT_MIN_SPEED {
                    continue;
                }
                // Half a block out from the face is the block it hit.
                let into = point + outward * 0.5;
                let target = match other {
                    Tag::Static { .. } => {
                        ImpactTarget::World(self.world_block_hit(manifold, side, into))
                    }
                    Tag::Content {
                        sublevel: other,
                        index: other_box,
                    } => {
                        let Some(block) = self.block_at(other, other_box, [into.x, into.y, into.z])
                        else {
                            continue;
                        };
                        ImpactTarget::SubLevel { id: other, block }
                    }
                };
                impacts.push(Impact {
                    sublevel: sublevel.id,
                    point: [point.x, point.y, point.z],
                    speed,
                    impulse: manifold.impulse,
                    mass,
                    other_mass,
                    block,
                    target,
                });
            }
        }
    }
    /// The world block a contact with the static box on the `side`th
    /// collider of `manifold` names: the one half a block into it from
    /// `into`, kept to that box's blocks, since a contact on the box's edge
    /// lies a hair outside it and would name the neighbour otherwise.
    fn world_block_hit(
        &self,
        manifold: &RecordedManifold,
        side: usize,
        into: Point<f32>,
    ) -> [i32; 3] {
        let hit = self.colliders.get(if side == 0 {
            manifold.second
        } else {
            manifold.first
        });
        hit.map_or_else(
            || [into.x, into.y, into.z].map(|value| value.floor() as i32),
            |hit| {
                let bounds = hit.compute_aabb();
                std::array::from_fn(|axis| {
                    (into[axis].floor() as i32).clamp(
                        bounds.mins[axis].floor() as i32,
                        bounds.maxs[axis].ceil() as i32 - 1,
                    )
                })
            },
        )
    }

    /// The block of sub-level `sublevel`'s box `box_index` that a world
    /// point lies in, in grid coordinates.
    fn block_at(&self, sublevel: u32, box_index: u32, world: [f32; 3]) -> Option<[i32; 3]> {
        let sublevel = self.sublevels.get(self.index_of(sublevel)?)?;
        let boxed = sublevel.content.as_ref()?.boxes.get(box_index as usize)?;
        let body = self.bodies.get(sublevel.body)?;
        let local = body
            .position()
            .inverse_transform_point(&point![world[0], world[1], world[2]]);
        let pivot: Vector<f32> = sublevel.pivot_offset.into();
        let block = [
            (local.x + pivot.x).floor() as i32,
            (local.y + pivot.y).floor() as i32,
            (local.z + pivot.z).floor() as i32,
        ];
        Some(std::array::from_fn(|axis| {
            block[axis].clamp(boxed.blocks[0][axis], boxed.blocks[1][axis])
        }))
    }

    /// Snapshots without stepping, for listing.
    #[must_use]
    pub fn snapshots(&self) -> Vec<BodySnapshot> {
        self.sublevels
            .iter()
            .filter_map(|sublevel| {
                let body = self.bodies.get(sublevel.body)?;
                let rotation = body.rotation();
                Some(BodySnapshot {
                    id: sublevel.id,
                    position: (*body.translation()).into(),
                    rotation: [rotation.i, rotation.j, rotation.k, rotation.w],
                    linear_velocity: (*body.linvel()).into(),
                    angular_velocity: (*body.angvel()).into(),
                })
            })
            .collect()
    }
}

/// The part of a box's face that a contact manifold touched.
struct Patch {
    /// The face's axis, and the box's blocks along it next to the face.
    axis: usize,
    face_block: i32,
    /// Where the face lies along the axis, from the pivot.
    face_offset: f32,
    /// The face's other two axes, and the first and last block along each
    /// that the contact patch covers.
    tangents: [usize; 2],
    first: [i32; 2],
    last: [i32; 2],
}

/// Which blocks of `boxed`, placed by `position`, met a contact with
/// normal `outward` (pointing out of the box) at the points of `manifold`.
/// The face is the box's along the normal; the contact points bound the
/// patch of it that touched, in grid coordinates.
fn contact_patch(
    boxed: &MaterialBox,
    position: &Isometry<f32>,
    pivot: Vector<f32>,
    manifold: &RecordedManifold,
    outward: Vector<f32>,
) -> Option<Patch> {
    let local_outward = position.rotation.inverse().transform_vector(&outward);
    let axis = (0..3)
        .max_by(|a, b| local_outward[*a].abs().total_cmp(&local_outward[*b].abs()))
        .unwrap_or(0);
    let tangents = match axis {
        0 => [1, 2],
        1 => [0, 2],
        _ => [0, 1],
    };
    let side = if local_outward[axis] >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let face_block = if side > 0.0 {
        boxed.blocks[1][axis]
    } else {
        boxed.blocks[0][axis]
    };
    let face_offset = boxed.centre[axis] + side * boxed.half_extents[axis];

    let mut low = [f32::MAX; 2];
    let mut high = [f32::MIN; 2];
    for point in &manifold.points {
        let local = position.inverse_transform_point(&point![point[0], point[1], point[2]]) + pivot;
        for (i, tangent) in tangents.into_iter().enumerate() {
            low[i] = low[i].min(local[tangent]);
            high[i] = high[i].max(local[tangent]);
        }
    }
    let mut first = [0; 2];
    let mut last = [0; 2];
    for i in 0..2 {
        let tangent = tangents[i];
        first[i] = (low[i].floor() as i32).max(boxed.blocks[0][tangent]);
        last[i] = (high[i].ceil() as i32 - 1).min(boxed.blocks[1][tangent]);
    }
    (first[0] <= last[0] && first[1] <= last[1]).then_some(Patch {
        axis,
        face_block,
        face_offset,
        tangents,
        first,
        last,
    })
}

/// What a balloon does right now, for display.
#[derive(Debug, Clone, PartialEq)]
pub struct BalloonInfo {
    pub capacity: u32,
    /// Lifting gas in the balloon, in cubic metres.
    pub fill: f32,
    /// What the gas lifts, in block masses.
    pub lift: f32,
}

/// A sub-level's content worked out for the physics, for display.
#[derive(Debug, Clone, PartialEq)]
pub struct AeroInfo {
    pub mass: f32,
    /// The body feels gravity and air.
    pub active: bool,
    pub throttle: f32,
    pub balloons: Vec<BalloonInfo>,
    pub thrusters: usize,
    pub surfaces: usize,
}

/// One substep of steering a body to `alignment`: turned to the
/// orientation, and the pivot brought onto its place in the blocks.
fn steer_to_alignment(body: &mut RigidBody, alignment: Alignment) {
    let [x, y, z, w] = alignment.orientation;
    let target = rapier3d::na::UnitQuaternion::new_normalize(Quaternion::new(w, x, y, z));
    let properties = &body.mass_properties().local_mprops;
    let frame = *properties
        .principal_inertia_local_frame
        .to_rotation_matrix()
        .matrix();
    let inertia =
        frame * Matrix3::from_diagonal(&properties.principal_inertia()) * frame.transpose();
    let rotation = *body.rotation().to_rotation_matrix().matrix();
    let inertia_world = rotation * inertia * rotation.transpose();

    // Turn towards the orientation.
    let error: Vector3<f32> = (target * body.rotation().inverse()).scaled_axis();
    let wanted = (error * ALIGN_TURN_SPEED).cap_magnitude(MAX_ALIGN_TURN_SPEED);
    let angular_acceleration = (wanted - *body.angvel()) * ALIGN_TURN_RESPONSE;
    body.add_torque(inertia_world * angular_acceleration, true);

    // Slide onto the blocks: the pivot to its place within them.
    let position = body.translation();
    let offset = Vector3::from(alignment.offset);
    let goal = (position - offset).map(f32::round) + offset;
    let spring = ((goal - position) * ALIGN_SHIFT_STIFFNESS).cap_magnitude(MAX_ALIGN_SHIFT);
    let acceleration: Vector3<f32> = spring - *body.linvel() * ALIGN_SHIFT_DAMPING;
    body.add_force(acceleration * body.mass(), true);
}

/// A body's inverse inertia about its centre of mass, in its own frame.
fn local_inverse_inertia(mprops: &MassProperties) -> Matrix3<f32> {
    let frame = *mprops
        .principal_inertia_local_frame
        .to_rotation_matrix()
        .matrix();
    let inverses = Vector3::from_fn(|axis, _| 1.0 / mprops.principal_inertia()[axis]);
    frame * Matrix3::from_diagonal(&inverses) * frame.transpose()
}

/// What a body brings to a spring or a magnet at the start of a step.
struct StepBody {
    pose: Isometry<f32>,
    linvel: Vector3<f32>,
    angvel: Vector3<f32>,
    inverse_mass: f32,
    inverse_inertia: Matrix3<f32>,
    /// In the body's own frame.
    centre_of_mass: Vector3<f32>,
}

impl StepBody {
    fn of(body: &RigidBody) -> Self {
        let mprops = &body.mass_properties().local_mprops;
        Self {
            pose: *body.position(),
            linvel: *body.linvel(),
            angvel: *body.angvel(),
            inverse_mass: mprops.inv_mass,
            inverse_inertia: local_inverse_inertia(mprops),
            centre_of_mass: mprops.local_com.coords,
        }
    }

    /// `Sable.HELPER.getVelocity`: how fast the point of the body that
    /// lies at the world `point` moves.
    fn velocity_at(&self, point: &Point<f32>) -> Vector3<f32> {
        // rapier's `velocity_at_point`: the speed of the centre of mass
        // and the spin about it.
        let mass = self.pose.transform_point(&Point::from(self.centre_of_mass));
        self.angvel.cross(&(point.coords - mass.coords)) + self.linvel
    }

    /// Sable's `getInverseNormalMass`: how readily a force along the world
    /// `direction`, at the body's own `point`, moves the body.
    fn inverse_normal_mass(&self, point: &[f32; 3], direction: &Vector3<f32>) -> f32 {
        let Some(normal) = direction.try_normalize(1.0e-6) else {
            return 0.0;
        };
        let local = self.pose.rotation.inverse_transform_vector(&normal);
        let lever = (Point::from(*point) - Point::from(self.centre_of_mass)).cross(&local);
        self.inverse_mass + lever.dot(&(self.inverse_inertia * lever))
    }

    /// Sable's rotational inverse mass: how readily a torque along the
    /// world `direction` turns the body.
    fn inverse_rotational_mass(&self, direction: &Vector3<f32>) -> f32 {
        let local = self.pose.rotation.inverse_transform_vector(direction);
        let turned = self
            .pose
            .rotation
            .transform_vector(&(self.inverse_inertia * local));
        direction.dot(&turned) / (direction.magnitude_squared() + 1.0e-12)
    }
}

/// What a pair's step does to each of its ends: a force and a torque in
/// the world.
type MagnetForces = [(Vector3<f32>, Vector3<f32>); 2];

/// Where a magnet's end is at the start of a step.
struct MagnetSpot {
    /// The sub-level it is on; `None` for one standing in the world.
    body: Option<StepBody>,
    /// The middle of its block in the world.
    at: Point<f32>,
    /// The middle of its block in its sub-level's own frame.
    own: [f32; 3],
    /// The way it faces, as long as its strength, in the world.
    moment: Vector3<f32>,
}

impl MagnetSpot {
    /// How readily the body moves along the world `direction`; nothing
    /// stands against a magnet in the world.
    fn inverse_normal_mass(&self, direction: &Vector3<f32>) -> f32 {
        self.body
            .as_ref()
            .map_or(0.0, |body| body.inverse_normal_mass(&self.own, direction))
    }

    /// How readily the body turns along the world `direction`.
    fn inverse_rotational_mass(&self, direction: &Vector3<f32>) -> f32 {
        self.body
            .as_ref()
            .map_or(0.0, |body| body.inverse_rotational_mass(direction))
    }

    /// How fast the point of the body at the world `point` moves; a magnet
    /// in the world stands still.
    fn velocity_at(&self, point: &Point<f32>) -> Vector3<f32> {
        self.body
            .as_ref()
            .map_or(Vector3::zeros(), |body| body.velocity_at(point))
    }

    /// How fast the body spins; a magnet in the world does not.
    fn angular_velocity(&self) -> Vector3<f32> {
        self.body
            .as_ref()
            .map_or(Vector3::zeros(), |body| body.angvel)
    }

    /// The body's orientation; a magnet in the world stands upright.
    fn orientation(&self) -> UnitQuaternion<f32> {
        self.body
            .as_ref()
            .map_or_else(UnitQuaternion::identity, |body| body.pose.rotation)
    }

    /// The lever a force at the world `point` works with: from the body's
    /// centre of mass; nothing for a magnet in the world.
    fn lever(&self, point: &Point<f32>) -> Vector3<f32> {
        self.body.as_ref().map_or(Vector3::zeros(), |body| {
            point.coords
                - body
                    .pose
                    .transform_point(&Point::from(body.centre_of_mass))
                    .coords
        })
    }
}

/// `preventPairFightingScale`: a pair that is not the closest either
/// connector has pulls in proportion to how much further off it is than
/// that one.
fn prevent_pair_fighting(distance: f32, closest: [f32; 2]) -> f32 {
    let nearest = closest[0].min(closest[1]);
    if nearest < distance * 0.9 {
        let k = nearest / (distance + 1.0e-5);
        k * k
    } else {
        1.0
    }
}

/// `(x, y, z, w)` as a unit quaternion.
fn quaternion(coords: [f32; 4]) -> UnitQuaternion<f32> {
    let [x, y, z, w] = coords;
    UnitQuaternion::new_normalize(Quaternion::new(w, x, y, z))
}

/// `SimMathUtils.clampQuaternionToGrid` over `GridQuats.REAL.opposite()`:
/// the half turn nearest `relative`, with the sign of each of its parts
/// taken as `relative` has it, so that dividing by it takes the nearest
/// half turn off.
fn nearest_half_turn(relative: UnitQuaternion<f32>) -> UnitQuaternion<f32> {
    let coords = *relative.as_vector();
    let signs = coords.map(|value| if value < 0.0 { -1.0 } else { 1.0 });
    let flattened = coords.component_mul(&signs);
    let mut best = OPPOSITE_GRID[0];
    let mut distance = f32::INFINITY;
    for candidate in OPPOSITE_GRID {
        let current = (flattened - *quaternion(candidate).as_vector()).norm_squared();
        if current < distance {
            distance = current;
            best = candidate;
        }
    }
    let signed = quaternion(best).as_vector().component_mul(&signs);
    UnitQuaternion::new_normalize(Quaternion::from(signed))
}

/// `MagnetPair.forceDistanceScale` for a power of two, and
/// `torqueDistanceScale` for one: a magnet's reach dies off with the
/// distance, and never grows past what it has a block away.
fn distance_scale(distance: f32, power: i32) -> f32 {
    if distance < 1.0 {
        1.0
    } else {
        1.0 / distance.powi(power)
    }
}

/// How much of a pair's pull is kept for it to stay within the `limit` of
/// the acceleration it reads.
fn limit_scale(acceleration: f32, limit: f32) -> f32 {
    if acceleration > limit {
        limit / acceleration
    } else {
        1.0
    }
}

/// `MagnetPair.getForce`: the force the two moments give the first magnet,
/// `relative` being the way from the second to it.
fn magnet_force(relative: Vector3<f32>, moment: Vector3<f32>, other: Vector3<f32>) -> Vector3<f32> {
    let along = moment.dot(&relative) * other.dot(&relative) / relative.magnitude_squared();
    other * moment.dot(&relative)
        + moment * other.dot(&relative)
        + relative * (moment.dot(&other) - 5.0 * along)
}

/// `MagnetPair.getTorque`: the torque the other magnet's moment gives the
/// magnet whose moment is `moment`, `relative` being the way to the other,
/// `distance` blocks off.
fn magnet_torque(
    relative: Vector3<f32>,
    moment: Vector3<f32>,
    other: Vector3<f32>,
    distance: f32,
) -> Vector3<f32> {
    moment.cross(&(relative * (3.0 * other.dot(&relative) / (distance * distance)) - other))
}

/// What a spring's step does to each end: an impulse and an angular
/// impulse, in the end's own frame.
struct SpringForces {
    own: (Vector3<f32>, Vector3<f32>),
    other: Option<(Vector3<f32>, Vector3<f32>)>,
}

/// `SpringBlockEntity.sable$physicsTick`: the step's impulses the `spring`
/// gives its own end and the other, when that is a sub-level too (its
/// body, and the point on it the spring works at); and whether the spring
/// is stretched past its snapping distance.
fn spring_forces(
    own: &StepBody,
    other: Option<(&StepBody, Point<f32>)>,
    spring: Spring,
) -> (SpringForces, bool) {
    let rotation = *own.pose.rotation.to_rotation_matrix().matrix();
    let centre = Point::from(spring.centre);
    let position_a = own.pose * centre;
    let normal_a = rotation * Vector3::from(spring.facing);
    let (block, facing) = match spring.other {
        SpringEnd::SubLevel { block, facing, .. } | SpringEnd::World { block, facing } => {
            (block, facing)
        }
    };
    // The spring spans to the other block's middle; its lever on the other
    // end is a quarter off that, where the spring itself sits.
    let (position_b, normal_b, velocity_b) = match other {
        Some((other, lever)) => (
            other.pose * Point::from(block),
            *other.pose.rotation.to_rotation_matrix().matrix() * Vector3::from(facing),
            other.velocity_at(&(other.pose * lever)),
        ),
        None => (Point::from(block), Vector3::from(facing), Vector3::zeros()),
    };
    let mut damping_point_force = (own.velocity_at(&position_a) - velocity_b) * -SPRING_DAMPING;

    let desired_length = spring.desired_length - SPRING_REST_OFFSET;
    let snapping = spring.desired_length * SNAP_FACTOR + SNAP_MARGIN;
    let apart = position_a.coords - position_b.coords;
    let stretched = apart.magnitude_squared() > snapping * snapping;

    let mut torque = normal_a.cross(&-normal_b) * (SPRING_ALIGNMENT * SUBSTEP_DT);

    // Both ends are drawn to the middle, less half the length the spring
    // rests at along the way they face. Two springs set to meet face each
    // other, so the way is from the other spring back towards this one.
    let medium_normal = normal_a.lerp(&-normal_b, 0.5);
    let middle = position_a.lerp(&position_b, 0.5);
    let desire_a = middle.coords - medium_normal * (desired_length / 2.0);
    let mut hookes_point_force = (desire_a - position_a.coords) * SPRING_STIFFNESS;

    let angvel_b = other.map_or(Vector3::zeros(), |(other, _)| other.angvel);
    let mut damping_torque = if medium_normal.magnitude_squared() > 0.0 {
        let along = medium_normal.normalize() * medium_normal.dot(&(own.angvel - angvel_b));
        along * -SPRING_SPIN_DAMPING
    } else {
        Vector3::zeros()
    };

    let scale = spring.size.scale();
    damping_point_force *= scale;
    hookes_point_force *= scale;
    torque *= scale;
    damping_torque *= scale;

    let side = |body: &StepBody, at: &Point<f32>, sign: f32| {
        let inverse = body.pose.rotation.inverse();
        let hooke = inverse.transform_vector(&(hookes_point_force * sign)) * SUBSTEP_DT;
        let (friction, friction_torque) =
            local_damping(body, at, damping_point_force * sign, damping_torque * sign);
        (
            friction + hooke,
            friction_torque
                + (at.coords - body.centre_of_mass).cross(&hooke)
                + inverse.transform_vector(&(torque * sign)),
        )
    };
    (
        SpringForces {
            own: side(own, &centre, 1.0),
            other: other.map(|(other, lever)| side(other, &lever, -1.0)),
        },
        stretched,
    )
}

/// `SpringBlockEntity.applyLocalDamping`: what damps the body over the
/// step, as an impulse and an angular impulse in its own frame. Each is
/// scaled so that it does not carry the body past standing still against
/// it.
fn local_damping(
    body: &StepBody,
    at: &Point<f32>,
    force: Vector3<f32>,
    torque: Vector3<f32>,
) -> (Vector3<f32>, Vector3<f32>) {
    let inverse = body.pose.rotation.inverse();
    let force = inverse.transform_vector(&force);
    let angular =
        inverse.transform_vector(&torque) + (at.coords - body.centre_of_mass).cross(&force);
    let expected = force * (body.inverse_mass * SUBSTEP_DT);
    let force_scale = clamping_factor(&inverse.transform_vector(&body.linvel), &expected);
    let expected = body.inverse_inertia * angular * SUBSTEP_DT;
    let torque_scale = clamping_factor(&inverse.transform_vector(&body.angvel), &expected);
    (
        force * (force_scale * SUBSTEP_DT),
        angular * (torque_scale * SUBSTEP_DT),
    )
}

/// `SpringBlockEntity.getClampingFactor`: how much of an impulse a body
/// moving at `current` may take, when the whole of it would change the
/// velocity by `expected`.
fn clamping_factor(current: &Vector3<f32>, expected: &Vector3<f32>) -> f32 {
    let k = -current.dot(expected);
    let v = current.magnitude_squared();
    if k < 0.0 {
        // Never speed the body up.
        0.0
    } else if 10.0 * k < v {
        // Too small to matter.
        1.0
    } else if v < 1.0e-10 {
        v / (k + 1.0e-10)
    } else {
        v * (1.0 - (-k / v).exp()) / k
    }
}

/// The sub-level's blocks in world coordinates: the lowest and highest
/// points its grid bounds reach once the body has turned.
fn world_bounds(
    body: &RigidBody,
    analysed: &Analysed,
    pivot_offset: [f32; 3],
) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    let Some(bounds) = analysed.bounds else {
        let position = body.translation();
        return (
            [position.x, position.y, position.z],
            [position.x, position.y, position.z],
        );
    };
    for corner in 0..8 {
        let mut local = [0.0; 3];
        for axis in 0..3 {
            let edge = if corner & (1 << axis) == 0 {
                bounds[0][axis] as f32
            } else {
                bounds[1][axis] as f32 + 1.0
            };
            local[axis] = edge - pivot_offset[axis];
        }
        let world = body.position() * point![local[0], local[1], local[2]];
        for axis in 0..3 {
            min[axis] = min[axis].min(world[axis]);
            max[axis] = max[axis].max(world[axis]);
        }
    }
    (min, max)
}

/// The ball a sub-level's blocks sweep as the body turns about its pivot:
/// its bounds once turned every way.
fn swept_bounds(
    body: &RigidBody,
    analysed: &Analysed,
    pivot_offset: [f32; 3],
) -> ([f32; 3], [f32; 3]) {
    let centre = body.translation();
    let Some(bounds) = analysed.bounds else {
        return ((*centre).into(), (*centre).into());
    };
    let mut radius = 0.0f32;
    for corner in 0..8 {
        let mut local = [0.0; 3];
        for axis in 0..3 {
            let edge = if corner & (1 << axis) == 0 {
                bounds[0][axis] as f32
            } else {
                bounds[1][axis] as f32 + 1.0
            };
            local[axis] = edge - pivot_offset[axis];
        }
        radius = radius.max(local.iter().map(|value| value * value).sum::<f32>().sqrt());
    }
    (
        std::array::from_fn(|axis| centre[axis] - radius),
        std::array::from_fn(|axis| centre[axis] + radius),
    )
}
fn expand_bounds(body: &RigidBody, blocks: ([f32; 3], [f32; 3]), direction: f32) -> [i32; 3] {
    let velocity = body.linvel();
    let mut edge = [0; 3];
    for axis in 0..3 {
        let drift = (velocity[axis] * SURROUNDINGS_LOOKAHEAD)
            .clamp(-SURROUNDINGS_LOOKAHEAD_CAP, SURROUNDINGS_LOOKAHEAD_CAP);
        let value = if direction < 0.0 {
            blocks.0[axis] - SURROUNDINGS_MARGIN + drift.min(0.0)
        } else {
            blocks.1[axis] + SURROUNDINGS_MARGIN + drift.max(0.0)
        };
        edge[axis] = if direction < 0.0 {
            value.floor() as i32
        } else {
            value.ceil() as i32
        };
    }
    edge
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.03,
            "expected ~{expected}, got {actual}"
        );
    }

    fn solid(x: i32, y: i32, z: i32) -> Voxel {
        Voxel::cube([x, y, z], 1.0)
    }

    fn wool(x: i32, y: i32, z: i32) -> Voxel {
        Voxel::cube([x, y, z], 0.25).with_kind(VoxelKind::Envelope)
    }

    fn slab(width: i32, depth: i32) -> Content {
        let mut voxels = Vec::new();
        for x in 0..width {
            for z in 0..depth {
                voxels.push(solid(x, 0, z));
            }
        }
        Content {
            pivot_offset: [width as f32 / 2.0, 0.5, depth as f32 / 2.0],
            voxels,
        }
    }

    /// A 5x5x5 wool shell around a 3x3x3 space, with a heater in its floor.
    fn balloon(output: f32) -> Content {
        let mut voxels = Vec::new();
        for x in -2i32..=2 {
            for y in -2i32..=3 {
                for z in -2i32..=2 {
                    if x.abs() == 2 || y.abs() == 2 || z.abs() == 2 {
                        voxels.push(wool(x, y, z));
                    }
                }
            }
        }
        voxels.push(Voxel::cube([0, -1, 0], 1.0).with_kind(VoxelKind::Heater { output }));
        Content {
            pivot_offset: [0.5; 3],
            voxels,
        }
    }

    /// Flat ground at `top`, filling whatever the request asks for.
    /// Every cell of a request, in order.
    fn request_region(request: &SurroundingsRequest) -> impl Iterator<Item = [i32; 3]> + use<'_> {
        (request.min[0]..=request.max[0]).flat_map(move |x| {
            (request.min[1]..=request.max[1])
                .flat_map(move |y| (request.min[2]..=request.max[2]).map(move |z| [x, y, z]))
        })
    }

    fn flat_ground(request: SurroundingsRequest, top: i32) -> Vec<Voxel> {
        let mut voxels = Vec::new();
        for x in request.min[0]..=request.max[0] {
            for y in request.min[1]..=request.max[1] {
                for z in request.min[2]..=request.max[2] {
                    if y < top {
                        voxels.push(Voxel::cube(
                            [x - request.min[0], y - request.min[1], z - request.min[2]],
                            2.0,
                        ));
                    }
                }
            }
        }
        voxels
    }

    /// Content, then matching flat ground, for sub-level `id`.
    fn land_on(system: &mut SubLevelSystem, id: u32, content: Content, top: i32) {
        assert!(system.set_content(id, content));
        let requests = system.take_surroundings_requests();
        assert_eq!(requests.len(), 1);
        let (_, request) = requests[0];
        assert!(system.set_surroundings(id, request, &flat_ground(request, top)));
    }

    /// The host's part of every tick: answer whatever surroundings the
    /// system asks for with flat ground.
    fn serve(system: &mut SubLevelSystem, top: i32) {
        serve_with(system, |request| flat_ground(*request, top));
    }

    fn serve_with(system: &mut SubLevelSystem, build: impl Fn(&SurroundingsRequest) -> Vec<Voxel>) {
        for (id, request) in system.take_surroundings_requests() {
            assert!(system.set_surroundings(id, request, &build(&request)));
        }
    }

    /// Steps until the body settles or `ticks` pass; returns its snapshot.
    fn settle(system: &mut SubLevelSystem, id: u32, ticks: usize) -> BodySnapshot {
        let mut body = system.snapshots()[0];
        for _ in 0..ticks {
            serve(system, 58);
            let step = system.step();
            body = step
                .bodies
                .into_iter()
                .find(|body| body.id == id)
                .unwrap_or(body);
        }
        body
    }

    #[test]
    fn a_body_outgrowing_its_surroundings_waits_for_the_next_sample() {
        // A slab given nothing to stand on falls; past the inner half of
        // what it was given, with the next sample still outstanding, it
        // waits instead of running off the edge of that world.
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.0, 0.0]);
        assert!(system.set_content(id, slab(4, 4)));
        let (_, request) = system.take_surroundings_requests().swap_remove(0);
        assert!(system.set_surroundings(id, request, &[]));
        let mut outstanding = Vec::new();
        let mut lowest = f32::MAX;
        for _ in 0..200 {
            let requests = system.take_surroundings_requests();
            if !requests.is_empty() {
                outstanding = requests;
            }
            system.step();
            lowest = lowest.min(system.snapshots()[0].position[1]);
        }
        assert_eq!(outstanding.len(), 1);
        assert!(lowest > request.min[1] as f32, "{lowest}");
        // Served with ground a little below where it waited, it carries on
        // down to it. (`settle` would serve ground at 58, above the body.)
        let (_, request) = outstanding[0];
        let top = request.min[1] + 2;
        for (id, request) in outstanding {
            assert!(system.set_surroundings(id, request, &flat_ground(request, top)));
        }
        let mut body = system.snapshots()[0];
        for _ in 0..200 {
            serve(&mut system, top);
            system.step();
            body = system.snapshots()[0];
        }
        assert!(
            body.position[1] > top as f32 + 0.25 && body.position[1] < top as f32 + 0.75,
            "{body:?}"
        );
    }

    #[test]
    fn a_sub_level_past_sable_height_limits_is_reported_gone() {
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.0, 0.0]);
        assert!(system.set_content(id, slab(4, 4)));
        assert!(system.step().gone.is_empty());
        assert!(system.set_body_pose(id, [0.0, -20_000.5, 0.0], [0.0, 0.0, 0.0, 1.0]));
        assert_eq!(system.step().gone, vec![id]);
    }

    #[test]
    fn a_docking_pair_draws_a_craft_to_a_world_connector_without_flinging_it() {
        // Two connectors facing each other, a block and two fifths out from
        // the craft's edge: the pair's force draws the craft resting on the
        // ground along the way between them, upright, and nothing grows.
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.5, 0.0]);
        land_on(&mut system, id, slab(4, 4), 64);
        let east = [0.5, 0.5, -0.5, 0.5];
        let west = [0.5, -0.5, 0.5, 0.5];
        let pair = DockPair {
            first: MagnetEnd::SubLevel {
                sublevel: id,
                centre: [2.9, 0.0, 0.0],
                moment: [31.6, 0.0, 0.0],
            },
            second: MagnetEnd::World {
                centre: [5.1, 64.5, 0.0],
                moment: [-31.6, 0.0, 0.0],
            },
            closest: [2.2, 2.2],
            facing: [east, west],
        };
        let mut fastest = 0.0f32;
        let mut fastest_turn = 0.0f32;
        for _ in 0..60 {
            serve(&mut system, 64);
            system.set_dock_pairs(&[pair]);
            system.step();
            let body = &system.snapshots()[0];
            fastest = fastest.max(Vector3::from(body.linear_velocity).magnitude());
            fastest_turn = fastest_turn.max(Vector3::from(body.angular_velocity).magnitude());
        }
        let body = system.snapshots()[0];
        assert!(body.position[0] > 0.5, "{:?}", body.position);
        assert!(fastest < 30.0, "fastest {fastest}");
        assert!(fastest_turn < 3.0, "fastest turn {fastest_turn}");
    }

    #[test]
    fn a_rope_sags_between_its_ends_and_reaches_no_further_than_its_segments() {
        // Six points strung between two anchors three blocks apart in the
        // world, two blocks of rope to spare: the ends stay pinned, the
        // middle falls under gravity and swings to rest, and no segment ever
        // runs past its length.
        let mut system = SubLevelSystem::new(Air::default());
        let points: Vec<[f32; 3]> = (0..6).map(|x| [x as f32, 64.5, 0.0]).collect();
        let strand = RopeStrand {
            id: 7,
            points,
            start: RopeEnd {
                sub_level: None,
                anchor: [0.0, 64.5, 0.0],
            },
            end: RopeEnd {
                sub_level: None,
                anchor: [3.0, 64.5, 0.0],
            },
            first_segment: 1.0,
        };
        system.set_ropes(std::slice::from_ref(&strand));
        let mut lowest = f32::MAX;
        for _ in 0..120 {
            system.set_ropes(std::slice::from_ref(&strand));
            system.step();
            let points = system.rope_points(7);
            assert_eq!(points.len(), 6);
            for pair in points.windows(2) {
                let apart = Vector3::from([
                    pair[1][0] - pair[0][0],
                    pair[1][1] - pair[0][1],
                    pair[1][2] - pair[0][2],
                ])
                .magnitude();
                assert!(apart <= 1.1, "segment {apart}");
            }
            lowest = lowest.min(points[2][1]);
        }
        let points = system.rope_points(7);
        assert_close(points[0][0], 0.0);
        assert_close(points[5][0], 3.0);
        assert_close(points[0][1], 64.5);
        assert_close(points[5][1], 64.5);
        // A catenary of five units across three hangs about 0.9 low.
        assert!(lowest < 63.8, "lowest {lowest}");

        // A winch pays out two points at the start: the strand grows by
        // them, and they are the ones that move.
        let mut grown = strand.clone();
        grown.points = vec![[0.0, 64.5, 0.0], [0.0, 64.5, 0.0]];
        grown.points.extend(strand.points);
        grown.first_segment = 0.4;
        system.set_ropes(std::slice::from_ref(&grown));
        system.step();
        let points = system.rope_points(7);
        assert_eq!(points.len(), 8);

        // Left out, the rope goes with its bodies.
        system.set_ropes(&[]);
        assert!(!system.has_rope(7));
        assert!(system.rope_points(7).is_empty());
    }

    #[test]
    fn a_taut_rope_stays_taut_with_a_sliver_of_a_first_segment() {
        // A rope tied between two holders four blocks and a hair apart: its
        // first segment is that hair, the rest whole, and the ends pinned as
        // far apart as the rope is long. Every segment keeps its reach; the
        // frame alignment an earlier stand-in needed flew such a strand
        // apart, its first two points nearly on top of each other.
        let mut system = SubLevelSystem::new(Air::default());
        let start = [247.5f32, 250.5, 244.5];
        let end = [243.5f32, 250.3125, 244.5];
        let apart = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
        let distance = (apart[0] * apart[0] + apart[1] * apart[1] + apart[2] * apart[2]).sqrt();
        let whole = distance.floor();
        let short = distance - whole;
        let way = [
            apart[0] / distance,
            apart[1] / distance,
            apart[2] / distance,
        ];
        let mut points = vec![start];
        for i in 0..(whole as usize + 1).max(1) {
            let reach = i as f32 + short;
            points.push([
                start[0] + way[0] * reach,
                start[1] + way[1] * reach,
                start[2] + way[2] * reach,
            ]);
        }
        let strand = RopeStrand {
            id: 9,
            points,
            start: RopeEnd {
                sub_level: None,
                anchor: start,
            },
            end: RopeEnd {
                sub_level: None,
                anchor: end,
            },
            first_segment: short,
        };
        for tick in 0..40 {
            system.set_ropes(std::slice::from_ref(&strand));
            system.step();
            let now = system.rope_points(9);
            let longest = now
                .windows(2)
                .map(|pair| {
                    let d = [
                        pair[1][0] - pair[0][0],
                        pair[1][1] - pair[0][1],
                        pair[1][2] - pair[0][2],
                    ];
                    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
                })
                .fold(0.0f32, f32::max);
            assert!(longest < 1.1, "tick {tick}: longest {longest}");
        }
    }

    #[test]
    fn a_swivels_servo_turns_its_plate_to_the_target_and_holds_it() {
        // Hinged about x at its own pivot and given a target angle, the plate
        // turns there; a target that then stops is held, and an unlocked
        // hinge (no stiffness) lets gravity swing it.
        let mut system = SubLevelSystem::new(Air::default());
        let id = airborne(&mut system, slab(2, 1), [0.0, 64.5, 0.0]);
        let servo = |goal: f32, stiffness: f32, damping: f32| Swivel {
            base: None,
            plate: id,
            anchor: [0.0, 64.5, 0.0],
            axis: [1.0, 0.0, 0.0],
            attach: [0.0, 0.0, 0.0],
            plate_axis: [1.0, 0.0, 0.0],
            goal,
            stiffness,
            damping,
        };
        let angle = |body: &BodySnapshot| 2.0 * (body.rotation[0]).atan2(body.rotation[3]);
        for _ in 0..40 {
            system.set_swivels(&[servo(1.0, 1600.0, 40.0)]);
            system.step();
        }
        let hinged = system.snapshots()[0];
        assert_close(hinged.position[1], 64.5);
        let turned = angle(&hinged);
        assert!(
            turned > 0.8 && turned < 1.2,
            "expected ~1 rad, got {turned}"
        );
        for _ in 0..20 {
            system.set_swivels(&[servo(1.0, 1600.0, 40.0)]);
            system.step();
        }
        let held = angle(&system.snapshots()[0]);
        assert!(
            (held - turned).abs() < 0.05,
            "drifted from {turned} to {held}"
        );
    }

    #[test]
    fn a_locked_body_stays_put_until_let_go() {
        // Shoved and locked, the body keeps its place against the shove and
        // the staff; let go, a shove moves it again.
        let mut system = SubLevelSystem::new(Air::default());
        let id = airborne(&mut system, slab(4, 4), [0.0, 64.5, 0.0]);
        assert!(system.drag(id, [0.0; 3], [0.0, 64.5, 0.0], [0.0, 0.0, 0.0, 1.0]));
        settle(&mut system, id, 2);
        assert_eq!(system.toggle_lock(id), Some(true));
        assert!(system.is_locked(id));
        let locked = system.snapshots()[0].position;
        assert!(system.punch(id, [1.9, 64.5, 1.9], [40.0, 0.0, 0.0]));
        settle(&mut system, id, 20);
        let held = system.snapshots()[0];
        assert!(held.linear_velocity.iter().all(|value| value.abs() < 0.01));
        for (axis, at) in locked.iter().enumerate() {
            assert!((held.position[axis] - at).abs() < 0.05, "{axis}");
        }
        assert_eq!(system.toggle_lock(id), Some(false));
        assert!(!system.is_locked(id));
        assert!(system.punch(id, [1.9, 64.5, 1.9], [40.0, 0.0, 0.0]));
        settle(&mut system, id, 20);
        let moved = system.snapshots()[0];
        assert!(moved.position[0] > locked[0] + 1.0, "{moved:?}");
    }

    #[test]
    fn a_dragged_body_follows_its_goal_held_up_and_turned() {
        // Nothing holds the body up but the staff: dragged to a point in the
        // air it settles there, turned as asked, and falls once let go.
        let mut system = SubLevelSystem::new(Air::default());
        let id = airborne(&mut system, slab(4, 4), [0.0, 64.5, 0.0]);
        let eighth = std::f32::consts::FRAC_PI_4;
        let half = [0.0, eighth.sin(), 0.0, eighth.cos()];
        let goal = [6.0, 80.0, -2.0];
        assert!(system.drag(id, [0.0; 3], goal, half));
        settle(&mut system, id, 120);
        let dragged = system.snapshots()[0];
        for (axis, at) in goal.iter().enumerate() {
            assert!(
                (dragged.position[axis] - at).abs() < 0.1,
                "{axis}: {dragged:?}"
            );
        }
        // A quarter turn about up: the body's x axis now points along the
        // world's negative z.
        let [x, y, z, w] = dragged.rotation;
        let x_axis_z = 2.0 * (x * z - y * w);
        assert!(x_axis_z < -0.95, "{dragged:?}");
        assert!(system.let_go_id(id));
        settle(&mut system, id, 40);
        assert!(system.snapshots()[0].position[1] < goal[1] - 5.0);
    }

    #[test]
    fn the_end_of_a_drag_takes_the_staffs_hold_and_leaves_a_lock() {
        // Dragged, then locked: the lock took the drag's place, and ending
        // the drag takes nothing, so the body stays where it was locked.
        let mut system = SubLevelSystem::new(Air::default());
        let id = airborne(&mut system, slab(4, 4), [0.0, 64.5, 0.0]);
        assert!(system.drag(id, [0.0; 3], [0.0, 64.5, 0.0], [0.0, 0.0, 0.0, 1.0]));
        settle(&mut system, id, 2);
        assert_eq!(system.toggle_lock(id), Some(true));
        assert!(!system.end_drag(id));
        assert!(system.is_locked(id));
        // Dragged again: ending the drag lets go of the body.
        assert_eq!(system.toggle_lock(id), Some(false));
        assert!(system.drag(id, [0.0; 3], [0.0, 64.5, 0.0], [0.0, 0.0, 0.0, 1.0]));
        assert!(system.end_drag(id));
        assert!(system.holds().next().is_none());
    }

    #[test]
    fn a_spun_body_turns_about_its_pivot() {
        // Turned a quarter turn a second about up, a body with no world
        // around it has turned a quarter turn after a second, right-handed,
        // and has not left its pivot; turned back, it is where it began.
        let mut system = SubLevelSystem::new(Air::default());
        let id = airborne(&mut system, slab(4, 4), [0.0, 64.5, 0.0]);
        let quarter = std::f32::consts::FRAC_PI_2;
        assert!(system.spin(id, [0.0, 1.0, 0.0], quarter));
        settle(&mut system, id, 20);
        let turned = system.snapshots()[0];
        let [x, y, z, w] = turned.rotation;
        assert!(y > 0.7 && y < 0.72, "{turned:?}");
        assert!(w > 0.7 && w < 0.72, "{turned:?}");
        assert!(x.abs() < 0.01 && z.abs() < 0.01, "{turned:?}");
        for (axis, at) in [0.0, 64.5, 0.0].iter().enumerate() {
            assert!((turned.position[axis] - at).abs() < 0.01, "{axis}");
        }
        assert!(system.set_spin_speed(id, -quarter));
        settle(&mut system, id, 20);
        let back = system.snapshots()[0];
        let [x, y, z, w] = back.rotation;
        assert!(
            w.abs() > 0.999 && x.abs() < 0.01 && y.abs() < 0.01 && z.abs() < 0.01,
            "{back:?}"
        );
        assert_eq!(
            system.spin_of(id).map(|spin| spin.axis),
            Some([0.0, 1.0, 0.0])
        );
        // Let go, it is a body like any other again: it falls.
        assert!(system.let_go_id(id));
        assert!(system.holds().next().is_none());
        assert_eq!(system.spin_of(id), None);
        settle(&mut system, id, 40);
        assert!(system.snapshots()[0].position[1] < 60.0);
    }

    #[test]
    fn a_turned_body_goes_through_the_ground_as_a_contraption_does() {
        // A rotating contraption has no terrain collision in Create, and
        // the body is kinematic while it turns: solid ground all around it
        // does not stop it, nor holds it up.
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.5, 0.0]);
        land_on(&mut system, id, slab(4, 4), 66);
        assert!(system.spin(id, [1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2));
        for _ in 0..20 {
            serve_with(&mut system, |request| flat_ground(*request, 66));
            system.step();
        }
        let turned = system.snapshots()[0];
        let [x, y, z, w] = turned.rotation;
        // A quarter turn about x.
        assert!(x > 0.7 && x < 0.72 && w > 0.7 && w < 0.72, "{turned:?}");
        assert!(y.abs() < 0.01 && z.abs() < 0.01, "{turned:?}");
        assert_close(turned.position[1], 64.5);
    }

    #[test]
    fn a_pull_draws_a_light_sub_level_to_its_goal_and_cannot_lift_a_heavy_one() {
        // A handle's pull brings a slab of four blocks up to its goal,
        // hanging a little below it under its weight. The same pull on a
        // slab past what its force can lift leaves that one falling:
        // `handleMaxForce` is the most a handle pulls with, whatever the
        // sub-level weighs.
        let mut system = SubLevelSystem::new(Air::default());
        let light = airborne(&mut system, slab(2, 2), [0.0, 64.0, 0.0]);
        let heavy = airborne(&mut system, slab(40, 40), [100.0, 64.0, 0.0]);
        let goal = [3.0, 67.0, -2.0];
        for _ in 0..60 {
            system.set_pulls(&[
                Pull {
                    sublevel: light,
                    anchor: [0.0; 3],
                    goal,
                },
                Pull {
                    sublevel: heavy,
                    anchor: [0.0; 3],
                    goal,
                },
            ]);
            system.step();
        }
        let light_at = system.snapshots()[0].position;
        for axis in 0..3 {
            assert!((light_at[axis] - goal[axis]).abs() < 0.3, "{light_at:?}");
        }
        assert!(system.snapshots()[1].position[1] < 50.0);
        // Let go, the light one falls too.
        system.set_pulls(&[]);
        for _ in 0..40 {
            system.step();
        }
        assert!(system.snapshots()[0].position[1] < light_at[1] - 5.0);
    }

    /// A medium spring in the one block of the `first` slab, facing the
    /// one block of the `second` slab, whose spring faces back: each
    /// spring's seat is a quarter of a block short of its block's middle,
    /// towards its own support.
    fn spring(first: u32, second: u32, desired_length: f32, snapping_time: f32) -> Spring {
        Spring {
            sublevel: first,
            centre: [-0.25, 0.0, 0.0],
            facing: [1.0, 0.0, 0.0],
            size: SpringSize::Medium,
            desired_length,
            snapping_time,
            other: SpringEnd::SubLevel {
                sublevel: second,
                centre: [0.25, 0.0, 0.0],
                block: [0.0, 0.0, 0.0],
                facing: [-1.0, 0.0, 0.0],
            },
        }
    }

    /// The second slab's distance east of the first.
    fn apart(system: &SubLevelSystem) -> f32 {
        let bodies = system.snapshots();
        bodies[1].position[0] - bodies[0].position[0]
    }

    #[test]
    fn a_spring_holds_two_sub_levels_at_the_length_it_rests_at_and_times_its_stretching() {
        // A spring of desired length 3.75 rests at three blocks from its
        // seat to the other block's middle, the slabs 2.75 apart. Left
        // there, it does nothing.
        let mut system = SubLevelSystem::new(Air::default());
        let first = airborne(&mut system, slab(1, 1), [0.0, 64.0, 0.0]);
        let second = airborne(&mut system, slab(1, 1), [2.75, 64.0, 0.0]);
        for _ in 0..60 {
            system.set_springs(&[spring(first, second, 3.75, 0.0)]);
            system.step();
        }
        assert_close(apart(&system), 2.75);

        // Stretched half a block, it draws the slabs back and they bounce
        // about that length, which is their average place.
        let mut system = SubLevelSystem::new(Air::default());
        let first = airborne(&mut system, slab(1, 1), [0.0, 64.0, 0.0]);
        let second = airborne(&mut system, slab(1, 1), [3.25, 64.0, 0.0]);
        let mut mean = 0.0;
        for tick in 0..60 {
            system.set_springs(&[spring(first, second, 3.75, 0.0)]);
            system.step();
            if tick == 0 {
                assert!(apart(&system) < 3.25, "{:?}", apart(&system));
            }
            if tick >= 40 {
                mean += apart(&system);
            }
        }
        assert_close(mean / 20.0, 2.75);

        // Stretched far past what it takes to snap, six blocks for a short
        // spring, it counts every step until the slabs have closed in.
        let mut system = SubLevelSystem::new(Air::default());
        let first = airborne(&mut system, slab(1, 1), [0.0, 64.0, 0.0]);
        let second = airborne(&mut system, slab(1, 1), [40.25, 64.0, 0.0]);
        system.set_springs(&[spring(first, second, 1.0, 0.0)]);
        let step = system.step();
        assert_close(step.snapping[0], TICK_DT);
        let mut snapping_time = step.snapping[0];
        let mut longest = snapping_time;
        for _ in 0..60 {
            system.set_springs(&[spring(first, second, 1.0, snapping_time)]);
            snapping_time = system.step().snapping[0];
            longest = longest.max(snapping_time);
        }
        assert!(longest > TICK_DT, "{longest}");
        assert_eq!(snapping_time, 0.0);
    }

    /// A magnet in the one block of the `first` slab and one in the
    /// `second`'s, facing `first_way` and `second_way` with the strength
    /// Simulated's `redstoneMagnetStrength` gives signal 15.
    fn magnets(first: u32, second: u32, first_way: [f32; 3], second_way: [f32; 3]) -> MagnetPair {
        let strength: f32 = 1000.0f32.sqrt();
        let moment = |way: [f32; 3]| way.map(|value| value * strength);
        MagnetPair {
            first: MagnetEnd::SubLevel {
                sublevel: first,
                centre: [0.0; 3],
                moment: moment(first_way),
            },
            second: MagnetEnd::SubLevel {
                sublevel: second,
                centre: [0.0; 3],
                moment: moment(second_way),
            },
        }
    }

    #[test]
    fn magnets_one_way_round_draw_their_sub_levels_together_and_face_to_face_push_them_apart() {
        // Both facing east, the second's north looks at the first's south,
        // and they draw together until the slabs touch.
        let mut system = SubLevelSystem::new(Air::default());
        let first = airborne(&mut system, slab(1, 1), [0.0, 64.0, 0.0]);
        let second = airborne(&mut system, slab(1, 1), [3.0, 64.0, 0.0]);
        let mut mean = 0.0;
        for tick in 0..60 {
            system.set_magnets(&[magnets(first, second, [1.0, 0.0, 0.0], [1.0, 0.0, 0.0])]);
            system.step();
            if tick >= 40 {
                mean += apart(&system);
            }
        }
        assert_close(mean / 20.0, 1.0);

        // North to north, they push each other away, less so the further
        // apart they get.
        let mut system = SubLevelSystem::new(Air::default());
        let first = airborne(&mut system, slab(1, 1), [0.0, 64.0, 0.0]);
        let second = airborne(&mut system, slab(1, 1), [3.0, 64.0, 0.0]);
        system.set_magnets(&[magnets(first, second, [1.0, 0.0, 0.0], [-1.0, 0.0, 0.0])]);
        system.step();
        assert!(apart(&system) > 3.0, "{:?}", apart(&system));
        for _ in 0..40 {
            system.step();
        }
        assert!(apart(&system) > 8.0, "{:?}", apart(&system));

        // Nine blocks apart they are out of each other's reach.
        let mut system = SubLevelSystem::new(Air::default());
        let first = airborne(&mut system, slab(1, 1), [0.0, 64.0, 0.0]);
        let second = airborne(&mut system, slab(1, 1), [9.0, 64.0, 0.0]);
        for _ in 0..40 {
            system.set_magnets(&[magnets(first, second, [1.0, 0.0, 0.0], [1.0, 0.0, 0.0])]);
            system.step();
        }
        assert_close(apart(&system), 9.0);
    }

    #[test]
    fn stepping_moves_a_shoved_body() {
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.0, 0.0]);
        assert!(system.set_content(id, slab(4, 4)));
        assert!(system.apply_velocity_change(id, [4.0, 0.0, 0.0]));

        let step = system.step();
        assert_eq!(step.bodies.len(), 1);
        // 4 blocks/s for one 50 ms tick; with no ground yet there is no
        // drag, so the shove carries over whole.
        assert_close(step.bodies[0].position[0], 0.2);
        assert_close(step.bodies[0].position[1], 64.0);
        assert_close(step.bodies[0].linear_velocity[0], 4.0);
    }

    #[test]
    fn overlapping_bodies_shove_each_other_apart() {
        let mut system = SubLevelSystem::new(Air::default());
        // Two single blocks spawned on the same spot are both sub-levels:
        // they collide, and the solver pushes them apart.
        let first = system.spawn([-39.5, 150.5, -39.5]);
        let second = system.spawn([-39.5, 150.5, -39.5]);
        assert!(system.set_content(first, slab(1, 1)));
        assert!(system.set_content(second, slab(1, 1)));
        for (_, request) in system.take_surroundings_requests() {
            // Nothing below them: they only have each other.
            assert!(system.set_surroundings(
                if system.aero_info(first).is_some_and(|info| !info.active) {
                    first
                } else {
                    second
                },
                request,
                &[],
            ));
        }
        for _ in 0..20 {
            system.step();
        }
        let bodies = system.snapshots();
        let apart = (bodies[0].position[0] - bodies[1].position[0]).abs()
            + (bodies[0].position[1] - bodies[1].position[1]).abs()
            + (bodies[0].position[2] - bodies[1].position[2]).abs();
        assert!(apart > 0.9, "only {apart} apart");
    }

    #[test]
    fn removing_a_body_retires_its_id() {
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.0, 0.0]);
        assert!(system.remove(id));

        assert!(system.snapshots().is_empty());
        assert!(!system.apply_velocity_change(id, [1.0, 0.0, 0.0]));
        assert!(!system.remove(id));
    }

    #[test]
    fn content_weighs_its_blocks_and_hovers_until_grounded() {
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 100.0, 0.0]);
        assert!(system.set_content(id, slab(4, 6)));
        assert!(
            system
                .aero_info(id)
                .is_some_and(|info| (info.mass - 24.0).abs() < 0.03 && !info.active)
        );
        for _ in 0..40 {
            assert_close(system.step().bodies[0].position[1], 100.0);
        }
    }

    #[test]
    fn content_rests_on_the_ground() {
        let mut system = SubLevelSystem::new(Air::default());
        // A 4x4 slab centred at y = 64.5 has its underside at 64.
        let id = system.spawn([10.3, 64.5, -7.2]);
        land_on(&mut system, id, slab(4, 4), 64);
        assert!(system.aero_info(id).is_some_and(|info| info.active));

        for _ in 0..120 {
            let body = system.step().bodies[0];
            assert_close(body.position[0], 10.3);
            assert_close(body.position[1], 64.5);
            assert_close(body.position[2], -7.2);
        }
    }

    #[test]
    fn content_falls_until_it_meets_the_ground() -> Result<(), &'static str> {
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 80.5, 0.0]);
        land_on(&mut system, id, slab(4, 4), 64);

        let mut hardest = 0.0f32;
        let mut lowest = f32::MAX;
        let mut landing_impacts = Vec::new();
        for _ in 0..200 {
            serve(&mut system, 64);
            let step = system.step();
            let body = &step.bodies[0];
            lowest = lowest.min(body.position[1]);
            hardest = hardest.max(
                step.impacts
                    .iter()
                    .map(|impact| impact.speed)
                    .fold(0.0, f32::max),
            );
            landing_impacts.extend(
                step.impacts
                    .iter()
                    .filter(|impact| impact.speed > 10.0)
                    .copied(),
            );
        }
        let body = system.snapshots()[0];
        // Falls about 15 blocks, lands with its underside on the ground,
        // and stays there.
        assert!(lowest >= 64.4, "sank to {lowest}");
        assert_close(body.position[1], 64.5);
        assert!(body.linear_velocity[1].abs() < 0.05);
        // The landing is reported as an impact into a world block.
        assert!(hardest > 10.0, "hardest impact {hardest}");
        // The landing comes with the momentum it transferred, the falling
        // body's mass, and the world's infinite one.
        let landing = landing_impacts.into_iter().next().ok_or("impact")?;
        assert!(landing.impulse > 0.0 && landing.impulse / SUBSTEP_DT > 25.0 * landing.mass);
        assert_eq!(landing.other_mass, f32::INFINITY);
        Ok(())
    }

    #[test]
    fn a_dropped_shell_lands_and_stays_put() {
        // A 9x7x7 wool shell dropped from 150 blocks up: it lands flat, on
        // the spot, and does not creep.
        let mut system = SubLevelSystem::new(Air::default());
        let mut voxels = Vec::new();
        for x in -4i32..=4 {
            for y in -3i32..=3 {
                for z in -4i32..=4 {
                    if x.abs() == 4 || y.abs() == 3 || z.abs() == 4 {
                        voxels.push(wool(x, y, z));
                    }
                }
            }
        }
        let id = system.spawn([-16.0, 208.5, -271.0]);
        land_on(
            &mut system,
            id,
            Content {
                pivot_offset: [0.5; 3],
                voxels,
            },
            58,
        );
        // The wool shell drags the air, so it falls at under ten blocks a
        // second: 150 blocks down takes a while.
        let body = settle(&mut system, id, 400);
        assert_close(body.position[0], -16.0);
        assert_close(body.position[1], 61.5);
        assert_close(body.position[2], -271.0);
        assert!(body.linear_velocity.iter().all(|value| value.abs() < 0.01));
        assert!(body.angular_velocity.iter().all(|value| value.abs() < 0.01));
    }

    #[test]
    fn surroundings_follow_a_moving_body() {
        let mut system = SubLevelSystem::new(Air::default());
        // Ground far below, so the body keeps the shove instead of braking
        // on it.
        let id = system.spawn([0.0, 200.5, 0.0]);
        land_on(&mut system, id, slab(4, 4), 64);
        assert!(system.take_surroundings_requests().is_empty());

        assert!(system.apply_velocity_change(id, [8.0, 0.0, 0.0]));
        let mut x = 0.0;
        for _ in 0..80 {
            x = system.step().bodies[0].position[0];
        }
        assert!(x > 6.0, "only reached {x}");
        let requests = system.take_surroundings_requests();
        assert_eq!(requests.len(), 1);
        let request = requests[0].1;
        assert!((request.min[0] + request.max[0]) as f32 / 2.0 - x < 8.0);
        assert!(system.set_surroundings(id, request, &flat_ground(request, 64)));
    }

    #[test]
    fn stale_surroundings_are_refused() {
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.5, 0.0]);
        assert!(system.set_content(id, slab(4, 4)));
        let requests = system.take_surroundings_requests();
        let (_, request) = requests[0];
        // A request that was cancelled is no longer pending.
        system.cancel_surroundings(id);
        assert!(!system.set_surroundings(id, request, &flat_ground(request, 64)));
        // Asking again yields the same request.
        assert_eq!(system.take_surroundings_requests(), vec![(id, request)]);
        assert!(system.set_surroundings(id, request, &flat_ground(request, 64)));
        // Ground delivered twice is not what was asked for either.
        assert!(!system.set_surroundings(id, request, &flat_ground(request, 64)));
    }

    #[test]
    fn a_hot_enough_balloon_lifts_its_ship() -> Result<(), &'static str> {
        // The shell weighs 98 blocks of wool, 24.5 masses. Its 26 cells of
        // hot air lift 39 at full heat, so a weak heater leaves it on the
        // ground and a proper one takes off.
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 66.5, 0.0]);
        land_on(&mut system, id, balloon(10.0), 64);
        for _ in 0..400 {
            serve(&mut system, 64);
            system.step();
        }
        let info = system.aero_info(id).ok_or("content set")?;
        // Gas creeps in with a nine second time constant, so after twenty
        // seconds it is nearly all there.
        assert!(
            (info.balloons[0].fill - 10.0).abs() < 0.2,
            "{}",
            info.balloons[0].fill
        );
        assert_close(system.snapshots()[0].position[1], 66.5);

        // Well clear of the first ship, since sub-levels now collide.
        let id = system.spawn([40.0, 66.5, 0.0]);
        land_on(&mut system, id, balloon(26.0), 64);
        let mut rising = false;
        // Airtight blocks drag the air, so the ship rises at a walking
        // pace once the gas has had its nine seconds.
        for _ in 0..800 {
            serve(&mut system, 64);
            let body = system.step().bodies[1];
            rising |= body.linear_velocity[1] > 0.05;
        }
        let body = system.snapshots()[1];
        assert!(rising, "never left the ground");
        assert!(body.position[1] > 80.0, "only reached {}", body.position[1]);
        // The gas sits over the middle of the shell, so it rises straight,
        // give or take the shuffle of leaving the ground.
        assert!(
            (body.position[0] - 40.0).abs() < 0.5,
            "{}",
            body.position[0]
        );
        assert!(body.position[2].abs() < 0.5, "{}", body.position[2]);
        Ok(())
    }

    #[test]
    fn thrusters_push_along_their_facing_under_throttle() {
        let mut system = SubLevelSystem::new(Air::default());
        // Two pistons facing +x, flush with the deck at the back corners:
        // their push evens out, so the ship moves straight.
        let mut content = slab(4, 4);
        for z in [0, 3] {
            content.voxels[z as usize].kind = VoxelKind::Thruster {
                direction: [1.0, 0.0, 0.0],
                rpm: 256.0,
            };
        }
        let id = system.spawn([0.0, 64.5, 0.0]);
        land_on(&mut system, id, content, 64);

        // Propellers spin as soon as they have rpm, unless throttled down.
        assert!(system.set_throttle(id, 0.0));
        for _ in 0..20 {
            serve(&mut system, 64);
            system.step();
        }
        assert_close(system.snapshots()[0].linear_velocity[0], 0.0);

        assert!(system.set_throttle(id, 1.0));
        for _ in 0..10 {
            serve(&mut system, 64);
            system.step();
        }
        let body = system.snapshots()[0];
        assert!(body.linear_velocity[0] > 1.0, "{}", body.linear_velocity[0]);
        // The ship stays on the ground and level; friction at its underside
        // pitches it down a touch, as braking would.
        assert!(
            (body.position[1] - 64.5).abs() < 0.1,
            "{}",
            body.position[1]
        );
        assert_close(body.position[2], 0.0);
        assert!(body.rotation[0].abs() < 0.05 && body.rotation[2].abs() < 0.01);
    }

    #[test]
    fn an_off_centre_thruster_turns_the_body() {
        let mut system = SubLevelSystem::new(Air::default());
        // One piston at a corner of the deck, flush with it, pushes only
        // that corner: the ship yaws.
        let mut content = slab(4, 4);
        content.voxels[0].kind = VoxelKind::Thruster {
            direction: [1.0, 0.0, 0.0],
            rpm: 256.0,
        };
        let id = system.spawn([0.0, 64.5, 0.0]);
        land_on(&mut system, id, content, 64);
        assert!(system.set_throttle(id, 1.0));
        for _ in 0..10 {
            serve(&mut system, 64);
            system.step();
        }
        let body = system.snapshots()[0];
        assert!(
            body.angular_velocity[1].abs() > 0.01,
            "{:?}",
            body.angular_velocity
        );
    }

    #[test]
    fn a_ship_stopped_by_a_wall_reports_where_it_hit() -> Result<(), &'static str> {
        let mut system = SubLevelSystem::new(Air::default());
        // A 4x4 slab on the ground, shoved into a five block pillar that
        // stands three blocks ahead of its east face. The scene lies within
        // one cell of the static world, so the ground under the slab is one
        // box.
        let id = system.spawn([8.0, 64.5, 8.0]);
        assert!(system.set_content(id, slab(4, 4)));
        let pillar = |request: &SurroundingsRequest| {
            let mut voxels = flat_ground(*request, 64);
            for y in 64..=68 {
                voxels.push(Voxel::cube(
                    [13 - request.min[0], y - request.min[1], 8 - request.min[2]],
                    2.0,
                ));
            }
            voxels
        };
        serve_with(&mut system, pillar);
        assert!(system.aero_info(id).is_some_and(|info| info.active));
        assert!(system.apply_velocity_change(id, [8.0, 0.0, 0.0]));

        let mut hit: Option<Impact> = None;
        for _ in 0..40 {
            serve_with(&mut system, pillar);
            for impact in system.step().impacts {
                if matches!(impact.target, ImpactTarget::World(_))
                    && impact.point[1] > 64.0
                    && hit.is_none_or(|known| impact.speed > known.speed)
                {
                    hit = Some(impact);
                }
            }
        }
        let hit = hit.ok_or("no impact reported")?;
        // The slab spans 6..10 and the pillar sits at x = 13: the ship rolls
        // three blocks, then its east face meets the pillar's west face.
        assert!(
            hit.point[0] > 11.9 && hit.point[0] < 13.1,
            "{:?}",
            hit.point
        );
        assert!(hit.speed > 2.0, "{}", hit.speed);
        let ImpactTarget::World([x, _, z]) = hit.target else {
            return Err("the ship hit something other than the world");
        };
        assert_eq!((x, z), (13, 8));
        assert_eq!(hit.block, [3, 0, 2]);
        Ok(())
    }

    #[test]
    fn a_cube_shatters_the_canopy_it_lands_on() {
        // A 9x7x9 stone cube falls from y 203 onto a 5x5 leaf canopy one
        // leaf thick at y 158, over a stone floor at y 150. The cube covers
        // every leaf with room to spare, so nothing but the leaves meets its
        // fall: each breaks, and with the world sampled again the cube goes
        // on to the floor. The canopy lies within one cell of the static
        // world, so it meets the cube as one box.
        let mut system = SubLevelSystem::new(Air::default());
        let mut voxels = Vec::new();
        for x in -4i32..=4 {
            for y in -3..=3 {
                for z in -4..=4 {
                    voxels.push(Voxel::cube([x, y, z], 2.0));
                }
            }
        }
        // Blocks sit on world blocks, as an assembled region's do.
        let id = system.spawn([3.5, 203.5, 3.5]);
        assert!(system.set_content(
            id,
            Content {
                pivot_offset: [0.5; 3],
                voxels,
            }
        ));
        let fragile = Material {
            fragile: true,
            ..Material::DEFAULT
        };
        // The leaves still standing, in world coordinates.
        let mut leaves: Vec<[i32; 3]> = (1..=5)
            .flat_map(|x| (1..=5).map(move |z| [x, 158, z]))
            .collect();
        let world = |leaves: &[[i32; 3]], request: &SurroundingsRequest| {
            let inside = |[x, y, z]: [i32; 3]| {
                (0..3).all(|axis| {
                    request.min[axis] <= [x, y, z][axis] && [x, y, z][axis] <= request.max[axis]
                })
            };
            let relative =
                |[x, y, z]: [i32; 3]| [x - request.min[0], y - request.min[1], z - request.min[2]];
            let mut voxels = Vec::new();
            for x in request.min[0]..=request.max[0] {
                for z in request.min[2]..=request.max[2] {
                    if inside([x, 150, z]) {
                        voxels.push(Voxel::cube(relative([x, 150, z]), 2.0));
                    }
                }
            }
            for leaf in leaves {
                if inside(*leaf) {
                    voxels.push(Voxel::cube_of(relative(*leaf), 0.25, fragile));
                }
            }
            voxels
        };
        serve_with(&mut system, |request| world(&leaves, request));
        assert!(system.aero_info(id).is_some_and(|info| info.active));

        let mut shattered = std::collections::HashSet::new();
        for _ in 0..300 {
            serve_with(&mut system, |request| world(&leaves, request));
            for impact in system.step().impacts {
                // The host's part: a leaf hit hard enough breaks, and the
                // world around the body is sampled again.
                if impact.speed >= 4.0
                    && let ImpactTarget::World(target) = impact.target
                    && let Some(at) = leaves.iter().position(|leaf| *leaf == target)
                {
                    leaves.swap_remove(at);
                    shattered.insert(target);
                    system.note_edit(target);
                }
            }
        }
        let under: std::collections::HashSet<[i32; 3]> = (1..=5)
            .flat_map(|x| (1..=5).map(move |z| [x, 158, z]))
            .collect();
        assert_eq!(shattered, under);
        assert!(leaves.is_empty());
        // With the canopy gone from under it, the cube comes to rest on the
        // floor, where it started falling from.
        let body = system.snapshots()[0];
        assert_close(body.position[1], 154.5);
        for horizontal in [body.position[0], body.position[2]] {
            assert!((horizontal - 3.5).abs() < 0.2, "{horizontal}");
        }
    }

    #[test]
    fn two_sub_levels_meeting_report_hitting_each_other() -> Result<(), &'static str> {
        // A stone cube dropped onto a slab that is a sub-level too: each
        // reports hitting the other, at the speed they closed.
        let mut system = SubLevelSystem::new(Air::default());
        let slab = (0..4)
            .flat_map(|x| {
                (0..4).map(move |z| {
                    Voxel::cube_of(
                        [x, 0, z],
                        1.0,
                        Material {
                            fragile: true,
                            ..Material::DEFAULT
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        let slab_id = system.spawn([0.0, 64.5, 0.0]);
        assert!(system.set_content(
            slab_id,
            Content {
                pivot_offset: [2.0, 0.5, 2.0],
                voxels: slab,
            }
        ));
        let cube = (0..2)
            .flat_map(|x| {
                (0..2).flat_map(move |y| (0..2).map(move |z| Voxel::cube([x, y, z], 2.0)))
            })
            .collect::<Vec<_>>();
        let cube_id = system.spawn([0.0, 70.5, 0.0]);
        assert!(system.set_content(
            cube_id,
            Content {
                pivot_offset: [1.0; 3],
                voxels: cube,
            }
        ));

        let mut cube_hit_slab = 0.0f32;
        let mut slab_hit_cube = 0.0f32;
        for _ in 0..120 {
            serve(&mut system, 64);
            for impact in system.step().impacts {
                match (impact.sublevel, impact.target) {
                    (sublevel, ImpactTarget::SubLevel { id, .. })
                        if sublevel == cube_id && id == slab_id =>
                    {
                        cube_hit_slab = cube_hit_slab.max(impact.speed);
                    }
                    (sublevel, ImpactTarget::SubLevel { id, .. })
                        if sublevel == slab_id && id == cube_id =>
                    {
                        slab_hit_cube = slab_hit_cube.max(impact.speed);
                    }
                    _ => {}
                }
            }
        }
        assert!(cube_hit_slab > 5.0, "{cube_hit_slab}");
        assert!(
            (cube_hit_slab - slab_hit_cube).abs() < 0.01,
            "{cube_hit_slab}"
        );
        // The two-block cube comes to rest on the slab.
        let cube = system
            .snapshots()
            .into_iter()
            .find(|body| body.id == cube_id)
            .ok_or("cube")?;
        assert_close(cube.position[1], 66.0);
        Ok(())
    }

    fn floating_block(material: FloatingMaterial) -> Content {
        Content {
            pivot_offset: [0.5; 3],
            voxels: vec![Voxel::cube([0, 0, 0], 1.0).with_kind(VoxelKind::Floating {
                material,
                scale: 1.0,
            })],
        }
    }

    /// Content dropped into open air, with nothing to land on.
    fn airborne(system: &mut SubLevelSystem, content: Content, at: [f32; 3]) -> u32 {
        let id = system.spawn(at);
        assert!(system.set_content(id, content));
        let requests = system.take_surroundings_requests();
        assert_eq!(requests.len(), 1);
        let (_, request) = requests[0];
        assert!(system.set_surroundings(id, request, &[]));
        id
    }

    #[test]
    fn a_thrust_at_the_body_turns_it_not_at_all() {
        // A propeller's push is given where its block is in the world: at
        // the body's own middle it speeds the body up and sets it turning
        // not at all, however far from the origin the body is. (A point
        // taken as body-local instead once flung a sub-level at a thousand
        // blocks a second.) A twin without the push shows what gravity alone
        // does.
        let mut system = SubLevelSystem::new(Air::default());
        let at = [3000.5, 100.0, -4000.5];
        let pushed = airborne(&mut system, slab(3, 3), at);
        let twin = airborne(&mut system, slab(3, 3), [at[0] + 100.0, at[1], at[2]]);
        system.set_thrusts(&[Thrust {
            sublevel: pushed,
            point: at,
            force: [0.0, 50.0, 0.0],
        }]);
        system.step();
        let bodies = system.snapshots();
        let of = |id| {
            bodies
                .iter()
                .find(|body| body.id == id)
                .map(|body| body.linear_velocity)
        };
        let (pushed, twin) = (of(pushed).unwrap_or_default(), of(twin).unwrap_or_default());
        assert!(
            pushed[1] > twin[1] + 1e-3,
            "pushed {pushed:?} against {twin:?}"
        );
        assert!(
            bodies
                .iter()
                .all(|body| body.angular_velocity[0].abs() < 1e-4)
        );
    }

    #[test]
    fn end_stone_and_levitite_hold_their_own_weight() {
        // One block of either lifts more than it weighs, but never enough
        // to rise: the lift gives way before its centre would accelerate
        // upwards. Sable's drag nudge leaves them sinking a slow tenth of a
        // block per second, which is Aeronautics' behaviour too.
        for material in [FloatingMaterial::END_STONE, FloatingMaterial::LEVITITE] {
            let mut system = SubLevelSystem::new(Air::default());
            let id = airborne(&mut system, floating_block(material), [0.0, 100.0, 0.0]);
            for _ in 0..200 {
                system.step();
            }
            let body = system.snapshots()[0];
            assert!(
                body.position[1] < 100.0 && body.position[1] > 98.5,
                "{material:?}: {:?}",
                body.position
            );
            assert!(
                (body.linear_velocity[1] + 0.13).abs() < 0.05,
                "{material:?}: {:?}",
                body.linear_velocity
            );
            system.remove(id);
        }
    }

    #[test]
    fn airtight_blocks_drag_the_air() -> Result<(), &'static str> {
        // A wool shell falls far slower than its weight alone would take
        // it: every airtight block drags. Stone of the same weight does not.
        let shell = |kind| {
            let mut voxels = Vec::new();
            for x in -4i32..=4 {
                for y in -3i32..=3 {
                    for z in -4i32..=4 {
                        if x.abs() == 4 || y.abs() == 3 || z.abs() == 4 {
                            voxels.push(Voxel::cube([x, y, z], 0.25).with_kind(kind));
                        }
                    }
                }
            }
            Content {
                pivot_offset: [0.5; 3],
                voxels,
            }
        };
        let mut system = SubLevelSystem::new(Air::default());
        // Within the air: the drag thins with the pressure, which is nil
        // near the build limit.
        let wool = airborne(&mut system, shell(VoxelKind::Envelope), [0.0, 100.0, 0.0]);
        let stone = airborne(&mut system, shell(VoxelKind::Solid), [100.0, 100.0, 0.0]);
        for _ in 0..300 {
            system.step();
        }
        let bodies = system.snapshots();
        let wool_body = bodies.iter().find(|body| body.id == wool).ok_or("wool")?;
        let stone_body = bodies.iter().find(|body| body.id == stone).ok_or("stone")?;
        assert!(
            wool_body.linear_velocity[1] > -10.0,
            "{:?}",
            wool_body.linear_velocity
        );
        assert!(
            stone_body.linear_velocity[1] < -40.0,
            "{:?}",
            stone_body.linear_velocity
        );
        Ok(())
    }

    #[test]
    fn sub_levels_float_in_liquids_by_their_density() -> Result<(), &'static str> {
        // Every block in a liquid is lifted by 10.5 per unit of volume
        // against its mass and dragged towards rest: planks (half a mass
        // per block) rise, stone (two) sinks, both slowly.
        let cube = |mass| {
            (0..2)
                .flat_map(|x| {
                    (0..2).flat_map(move |y| (0..2).map(move |z| Voxel::cube([x, y, z], mass)))
                })
                .collect::<Vec<_>>()
        };
        let mut system = SubLevelSystem::new(Air::default());
        let planks = system.spawn([0.0, 0.0, 0.0]);
        assert!(system.set_content(
            planks,
            Content {
                pivot_offset: [1.0; 3],
                voxels: cube(0.5),
            }
        ));
        let stone = system.spawn([100.0, 0.0, 0.0]);
        assert!(system.set_content(
            stone,
            Content {
                pivot_offset: [1.0; 3],
                voxels: cube(2.0),
            }
        ));
        let water = |request: &SurroundingsRequest| {
            request_region(request)
                .map(|cell| {
                    Voxel::liquid([
                        cell[0] - request.min[0],
                        cell[1] - request.min[1],
                        cell[2] - request.min[2],
                    ])
                })
                .collect::<Vec<_>>()
        };
        serve_with(&mut system, water);
        for _ in 0..100 {
            serve_with(&mut system, water);
            system.step();
        }
        let bodies = system.snapshots();
        let planks = bodies
            .iter()
            .find(|body| body.id == planks)
            .ok_or("planks")?;
        let stone = bodies.iter().find(|body| body.id == stone).ok_or("stone")?;
        assert!(
            planks.linear_velocity[1] > 0.3,
            "{:?}",
            planks.linear_velocity
        );
        assert!(planks.position[1] > 0.5, "{:?}", planks.position);
        assert!(
            stone.linear_velocity[1] < -0.5,
            "{:?}",
            stone.linear_velocity
        );
        assert!(
            stone.linear_velocity[1] > -10.0,
            "{:?}",
            stone.linear_velocity
        );
        Ok(())
    }

    #[test]
    fn alignment_turns_a_quarter_and_centres_the_pivot() -> Result<(), &'static str> {
        // A slab resting off-centre, told to turn a quarter: it turns to
        // within Sable's tolerance and settles with its pivot back on its
        // block corner, while staying on the ground.
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([10.3, 64.5, -7.2]);
        land_on(&mut system, id, slab(4, 4), 64);
        let half = std::f32::consts::FRAC_PI_4;
        // The slab's pivot sits at a block corner.
        assert!(system.set_alignment(
            id,
            Some(Alignment {
                orientation: [0.0, half.sin(), 0.0, half.cos()],
                offset: [0.0, 0.5, 0.0],
            })
        ));
        let mut settled = 0;
        for _ in 0..80 {
            serve(&mut system, 64);
            system.step();
            let (angle, distance) = system.alignment_error(id).ok_or("aligning")?;
            settled = if angle <= 0.07 && distance <= 0.2 {
                settled + 1
            } else {
                0
            };
        }
        assert!(settled >= 40, "held its alignment for only {settled} ticks");
        let body = system.snapshots()[0];
        assert_close(body.position[1], 64.5);
        assert!(
            (body.position[0] - 10.0).abs() < 0.2,
            "{}",
            body.position[0]
        );
        assert!(
            (body.position[2] - -7.0).abs() < 0.2,
            "{}",
            body.position[2]
        );

        // Let go, the slab stays where it was put.
        assert!(system.set_alignment(id, None));
        assert!(system.alignment_error(id).is_none());
        Ok(())
    }

    #[test]
    fn a_punch_off_centre_turns_the_body_and_meets_more_mass() -> Result<(), &'static str> {
        // A 3x3 slab of 1-mass blocks on the ground. Its centre of mass is
        // the body's place: a punch there only slides it; the same punch at
        // a corner also yaws it, and Sable's inverse normal mass, which sets
        // how hard a punch lands, is the larger for it.
        let mut system = SubLevelSystem::new(Air::default());
        let id = system.spawn([0.0, 64.5, 0.0]);
        land_on(&mut system, id, slab(3, 3), 64);
        let centre = [0.0, 64.5, 0.0];
        let corner = [1.4, 64.5, 1.4];
        let straight = system
            .inverse_normal_mass(id, centre, [1.0, 0.0, 0.0])
            .ok_or("body")?;
        let turned = system
            .inverse_normal_mass(id, corner, [1.0, 0.0, 0.0])
            .ok_or("body")?;
        assert!((straight - 1.0 / 9.0).abs() < 1.0e-4, "{straight}");
        assert!(turned > straight, "{turned}");

        assert!(system.punch(id, centre, [9.0, 0.0, 0.0]));
        let body = system.snapshots()[0];
        assert_close(body.linear_velocity[0], 1.0);
        assert!(body.angular_velocity.iter().all(|value| value.abs() < 0.01));
        // The yaw a corner punch gives: the lever times the impulse, over
        // the slab's inertia about the vertical (1/6 per block, plus each
        // block's distance from the centre), about 0.93 rad/s.
        assert!(system.punch(id, corner, [9.0, 0.0, 0.0]));
        let body = system.snapshots()[0];
        assert_close(body.linear_velocity[0], 2.0);
        assert_close(body.angular_velocity[1], 0.93);
        Ok(())
    }

    #[test]
    fn collider_tags_round_trip() {
        for tag in [
            Tag::Content {
                sublevel: 7,
                index: 3,
            },
            Tag::Static {
                sublevel: 70_000,
                index: 0,
            },
        ] {
            assert_eq!(Tag::decode(tag.encode()), Some(tag));
        }
        assert_eq!(Tag::decode(0), None);
    }
}
