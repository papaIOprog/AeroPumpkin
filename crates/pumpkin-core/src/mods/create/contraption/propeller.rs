//! Create: Aeronautics' propellers: the wooden, andesite and smart
//! propellers, and the propeller bearings, which turn the sails before them
//! and push the sub-level they stand on.
//!
//! A propeller pushes its sub-level by its thrust and shoves what stands in
//! its airflow; both grow with how fast it turns. `A:` is
//! `dev.eriksonn.aeronautics.content`, `S:` `dev.ryanhcode.sable.api`. The
//! physics is fed every tick by `world::sublevel::propeller`, which asks
//! every propeller on a sub-level what it pushes.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::block_state::BlockStateId;
use pumpkin_data::mods;
use pumpkin_data::{BlockDirection, BlockId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::entity::{ContraptionKind, ControlledContraptionEntity};
use super::gather;
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, SetValueSettingsArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::value_settings::feedback_sound;
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::simulated::directional_axis::{direction_name, facing, with};
use crate::world::World;

/// The block entity types of the propellers, as the clients name them.
pub const WOODEN_PROPELLER: &str = "aeronautics:wooden_propeller";
pub const ANDESITE_PROPELLER: &str = "aeronautics:andesite_propeller";
pub const SMART_PROPELLER: &str = "aeronautics:smart_propeller";
pub const PROPELLER_BEARING: &str = "aeronautics:propeller_bearing";
pub const GYROSCOPIC_PROPELLER_BEARING: &str = "aeronautics:gyroscopic_propeller_bearing";
/// `AeroEntityTypes.PROPELLER_CONTROLLED_CONTRAPTION`.
pub const PROPELLER_CONTRAPTION_ENTITY: &str = "aeronautics:propeller_bearing_contraption";

/// `AeroPhysics`: each propeller's thrust, in pN per degree a tick, and
/// airflow, in m/s per degree a tick.
const WOODEN_THRUST: f64 = 1.0;
const WOODEN_AIRFLOW: f64 = 0.1;
const WOODEN_RADIUS: f64 = 1.5;
const ANDESITE_THRUST: f64 = 1.0;
const ANDESITE_AIRFLOW: f64 = 0.1;
const SMART_THRUST: f64 = 1.0;
const SMART_AIRFLOW: f64 = 0.1;
const SMALL_RADIUS: f64 = 1.0;
/// `BasePropellerBlockEntity.getOffset`: where the blades sit along the way
/// the propeller faces.
const SMALL_OFFSET: f64 = 3.0 / 16.0;
const SMART_OFFSET: f64 = 10.0 / 16.0;
/// `AeroPhysics.propellerBearingThrust` and `propellerBearingAirflowMult`.
const BEARING_THRUST: f64 = 0.2;
const BEARING_AIRFLOW: f64 = 0.05;
/// `BearingContraptionMixin`: the fewest sails a propeller bearing takes.
const MIN_PROPELLER_SAILS: i32 = 2;
/// `calculateStressApplied`: the fewest sails a propeller bearing is
/// charged for.
const MIN_CHARGED_SAILS: f32 = 2.0;
/// `CStress.setImpact` on the propeller bearings, per sail.
const BEARING_IMPACT: f32 = 1.0;
/// `PropellerAirParticle.frictionScale` and `lifeTime`: how the airflow
/// dies out along its column.
pub(crate) const AIRFLOW_FRICTION: f64 = 0.2;
pub(crate) const AIRFLOW_LIFETIME: f64 = 20.0;
/// The speed a turning propeller's blades are shown at: `convertToAngular`.
const DEGREES_PER_RPM: f32 = 3.0 / 10.0;
/// `Mth.lerp`'s share the small propellers take of their network's speed
/// each tick.
const SMALL_SPEED_LERP: f32 = 0.15;
/// `getLazyTickRate`: every so many ticks the clients hear the angle.
const SYNC_TICKS: u32 = 3;

/// Which small propeller a block entity is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropellerKind {
    Wooden,
    Andesite,
    /// The smart propeller hangs from the ceiling or stands on the floor,
    /// turning about Y, and swivels with the sub-level's tilt.
    Smart,
}

impl PropellerKind {
    /// The block entity type's kind.
    #[must_use]
    pub fn of(kind: &str) -> Option<Self> {
        match kind {
            WOODEN_PROPELLER => Some(Self::Wooden),
            ANDESITE_PROPELLER => Some(Self::Andesite),
            SMART_PROPELLER => Some(Self::Smart),
            _ => None,
        }
    }

    const fn config_thrust(self) -> f64 {
        match self {
            Self::Wooden => WOODEN_THRUST,
            Self::Andesite => ANDESITE_THRUST,
            Self::Smart => SMART_THRUST,
        }
    }

    const fn config_airflow(self) -> f64 {
        match self {
            Self::Wooden => WOODEN_AIRFLOW,
            Self::Andesite => ANDESITE_AIRFLOW,
            Self::Smart => SMART_AIRFLOW,
        }
    }

    const fn radius(self) -> f64 {
        match self {
            Self::Wooden => WOODEN_RADIUS,
            Self::Andesite | Self::Smart => SMALL_RADIUS,
        }
    }

    const fn offset(self) -> f64 {
        match self {
            Self::Smart => SMART_OFFSET,
            Self::Wooden | Self::Andesite => SMALL_OFFSET,
        }
    }
}

/// What a turning propeller is, as Sable's `BlockEntityPropeller` and
/// `PropellerActorBehaviour` have it: what it pushes, and where.
pub trait Propeller {
    /// `getThrust`, in pN.
    fn thrust(&self, world: &Arc<World>) -> f64;
    /// `getAirflow`, in m/s.
    fn airflow(&self, world: &Arc<World>) -> f64;
    /// `isActive`: whether it pushes at all.
    fn active(&self) -> bool;
    /// The way it pushes, in its block's own frame.
    fn thrust_direction(&self, world: &Arc<World>) -> Vector3<f64>;
    /// `PropellerActorBehaviour.getLayers`: each ring of blades, as its
    /// offset along the thrust and its outer radius.
    fn layers(&self) -> Vec<(f64, f64)>;
    /// The block the propeller is.
    fn position(&self) -> BlockPos;

    /// `getAirflowTickSpeed`: the airflow in metres a tick.
    fn airflow_tick(&self, world: &Arc<World>) -> f64 {
        self.airflow(world) / 20.0
    }

    /// `getParticleRange`: how far the airflow reaches before it dies out,
    /// in blocks; negative when it blows the other way.
    fn particle_range(&self, world: &Arc<World>) -> f64 {
        let tick = self.airflow_tick(world);
        tick.signum() * (tick.abs() * AIRFLOW_FRICTION * AIRFLOW_LIFETIME).ln_1p()
            / AIRFLOW_FRICTION
    }
}

/// Aeronautics' `BasePropellerBlockEntity`: the wooden, andesite and smart
/// propellers.
pub struct PropellerBlockEntity {
    position: BlockPos,
    kind: PropellerKind,
    kinetic: KineticCell,
    /// `rotationSpeed`, in degrees a tick, as the clients see the blades.
    rotation_speed: Mutex<f32>,
    /// The smart propeller's `hingeAngle`, in degrees.
    hinge_angle: Mutex<f32>,
}

impl PropellerBlockEntity {
    #[must_use]
    pub fn new(kind: PropellerKind, position: BlockPos) -> Self {
        Self {
            position,
            kind,
            kinetic: Mutex::new(KineticData::default()),
            rotation_speed: Mutex::new(0.0),
            hinge_angle: Mutex::new(0.0),
        }
    }

    #[must_use]
    pub fn read(kind: PropellerKind, nbt: &NbtCompound, position: BlockPos) -> Self {
        let propeller = Self::new(kind, position);
        *propeller.lock_kinetic() = kinetics::read_nbt(nbt);
        *propeller
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("RotationSpeed").unwrap_or(0.0);
        propeller
    }

    fn lock_kinetic(&self) -> std::sync::MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rotation_speed(&self) -> f32 {
        *self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getDirectionIndependentSpeed`: how fast the blades turn, by the way
    /// the block faces, reversed with `reversed`.
    fn direction_independent_speed(&self, world: &Arc<World>) -> f32 {
        let state = world.get_block_state_id(&self.position);
        let step = if self.kind == PropellerKind::Smart {
            1.0
        } else {
            facing(state).map_or(1.0, |facing| {
                let offset = facing.to_offset();
                (offset.x + offset.y + offset.z) as f32
            })
        };
        let reversed = mods::state_prop(state, "reversed") == Some("true");
        step * self.rotation_speed() * (10.0 / 3.0) * if reversed { -1.0 } else { 1.0 }
    }

    /// `updateRotationSpeed`: the blades follow the network's speed,
    /// `Mth.lerp(0.15, ...)`.
    fn update_rotation_speed(&self) {
        let data = self.lock_kinetic();
        let next = if data.speed == 0.0 || data.over_stressed {
            0.0
        } else {
            data.speed * DEGREES_PER_RPM
        };
        drop(data);
        let mut rotation = self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *rotation = rotation.mul_add(1.0 - SMALL_SPEED_LERP, next * SMALL_SPEED_LERP);
    }

    /// `getHingeAngle`: the smart propeller swivels with its sub-level's
    /// tilt, within 45 degrees, and hangs from the ceiling upside down.
    fn update_hinge(&self, world: &Arc<World>) {
        if self.kind != PropellerKind::Smart {
            return;
        }
        let state = world.get_block_state_id(&self.position);
        let target = if mods::state_prop(state, "ceiling") == Some("true") {
            180.0
        } else {
            // The sub-level's up, in the block's frame: how far it is
            // tipped about the hinge.
            let up = world.sublevel_orientation_at(&self.position).map_or(
                Vector3::new(0.0, 1.0, 0.0),
                |orientation| {
                    crate::world::sublevel::rotate(orientation, Vector3::new(0.0, 1.0, 0.0))
                },
            );
            let hinge_axis_z = mods::state_prop(state, "axis") == Some("x");
            let tip = if hinge_axis_z { up.z } else { -up.x };
            (tip.clamp(-1.0, 1.0).asin() * 180.0 / std::f64::consts::PI).clamp(-45.0, 45.0)
        };
        let mut hinge = self
            .hinge_angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // `LerpedFloat.chase(0, 0.1f, LINEAR)`: a tenth of the way each tick.
        *hinge += (target as f32 - *hinge) * 0.1;
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }
}

impl Propeller for PropellerBlockEntity {
    fn thrust(&self, world: &Arc<World>) -> f64 {
        f64::from(self.direction_independent_speed(world)) * self.kind.config_thrust()
    }

    fn airflow(&self, world: &Arc<World>) -> f64 {
        f64::from(self.direction_independent_speed(world)) * self.kind.config_airflow()
    }

    fn active(&self) -> bool {
        self.rotation_speed().abs() > 0.01
    }

    /// `prop.setThrustDirection`: the way the block faces, or the smart
    /// propeller's swivel.
    fn thrust_direction(&self, world: &Arc<World>) -> Vector3<f64> {
        let state = world.get_block_state_id(&self.position);
        if self.kind != PropellerKind::Smart {
            let facing = facing(state).unwrap_or(BlockDirection::Up);
            return Vector3::new(
                f64::from(facing.to_offset().x),
                f64::from(facing.to_offset().y),
                f64::from(facing.to_offset().z),
            );
        }
        let hinge_axis_z = mods::state_prop(state, "axis") == Some("x");
        // `setThrustDirection`: up, turned by the hinge about the block's
        // axis' clockwise direction.
        let hinge = f64::from(
            *self
                .hinge_angle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let (sin, cos) = hinge.to_radians().sin_cos();
        if hinge_axis_z {
            Vector3::new(sin, cos, 0.0)
        } else {
            Vector3::new(0.0, cos, sin)
        }
    }

    fn layers(&self) -> Vec<(f64, f64)> {
        vec![(self.kind.offset(), self.kind.radius())]
    }

    fn position(&self) -> BlockPos {
        self.position
    }
}

impl KineticEntity for PropellerBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }
}

impl BlockEntity for PropellerBlockEntity {
    /// `BasePropellerBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let was_active = self.active();
        self.update_rotation_speed();
        self.update_hinge(world);
        if was_active || self.active() {
            // The clients draw the blades by `RotationSpeed` (including the final stop to 0).
            self.tell(world);
        }
    }

    /// `write`: the kinetics', and the blades' speed the clients draw by.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
        nbt.put_float("RotationSpeed", self.rotation_speed());
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(PropellerKind::Wooden, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        match self.kind {
            PropellerKind::Wooden => WOODEN_PROPELLER,
            PropellerKind::Andesite => ANDESITE_PROPELLER,
            PropellerKind::Smart => SMART_PROPELLER,
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// `BearingSlowdownController`: how a propeller bearing winds down to a
/// stop where its sails look the same.
#[derive(Debug, Default)]
pub(crate) struct Slowdown {
    pub(crate) max_time: f32,
    pub(crate) initial_velocity: f32,
    pub(crate) clamped_time: f32,
    pub(crate) countdown: f32,
    pub(crate) initial_angle: f32,
    pub(crate) symmetry_angle: f32,
    pub(crate) linear_distance: f32,
    pub(crate) scaled_offset: f32,
    pub(crate) target_stopping_point: f32,
}

/// `BearingSlowdownController.TIMER_SCALE` and `SMOOTHING_FACTOR`.
pub(crate) const SLOWDOWN_SCALE: f32 = 3.5;
const SMOOTHING: f32 = 2.5;
const SLOWDOWN_MAX_TIME: f32 = 30.0;

impl Slowdown {
    /// `generate`.
    pub(crate) fn generate(
        &mut self,
        max_time: f32,
        initial_angle: f32,
        initial_velocity: f32,
        symmetry_angle: f32,
    ) {
        self.max_time = max_time.min(SLOWDOWN_MAX_TIME);
        self.symmetry_angle = symmetry_angle;
        self.initial_angle = initial_angle;
        self.initial_velocity = initial_velocity;
        self.max_time *= (symmetry_angle / 90.0).sqrt();
        self.generate_constants();
        self.clamp_velocity();
        self.countdown = self.clamped_time;
    }

    /// `generateConstants`.
    pub(crate) fn generate_constants(&mut self) {
        self.linear_distance = self.max_time * self.initial_velocity;
        let optimal = self.initial_angle + self.linear_distance / SMOOTHING;
        self.target_stopping_point = self.symmetry_angle * (optimal / self.symmetry_angle).round();
        self.scaled_offset = self.angle_offset() * SMOOTHING + self.linear_distance;
    }

    fn angle_offset(&self) -> f32 {
        self.initial_angle - self.target_stopping_point
    }

    /// `applyVelocityClamping`: a slow propeller takes less time.
    pub(crate) fn clamp_velocity(&mut self) {
        let offset = self.angle_offset();
        let a = (1.0 + SMOOTHING) * offset + self.linear_distance;
        let b = (1.0 + SMOOTHING) * (SMOOTHING * offset + self.linear_distance);
        let normalized = (a + self.linear_distance) / b;
        let mut max_velocity = self.initial_velocity.abs();
        if b.abs() > 0.001 && (0.0..1.0).contains(&normalized) {
            let turnaround = -a * ((SMOOTHING - 1.0) * a / b).powf(SMOOTHING - 1.0) / self.max_time;
            max_velocity = max_velocity.max(turnaround.abs());
        }
        let target_clamp = 120.0 / self.max_time;
        if max_velocity < target_clamp {
            self.clamped_time = (self.max_time * max_velocity / target_clamp).max(2.0);
            self.linear_distance = self.clamped_time * self.initial_velocity;
        } else {
            self.clamped_time = self.max_time;
        }
    }

    /// `stepGoal`: whether the slowdown has come to its end.
    pub(crate) fn step_goal(&mut self) -> bool {
        if self.countdown > 0.0 {
            self.countdown -= 1.0;
            if self.countdown <= 0.5 {
                self.countdown = 0.0;
                return true;
            }
        }
        false
    }

    /// `getAngle`.
    pub(crate) fn angle(&self) -> f32 {
        self.angle_at(0.0)
    }

    /// `getAngle(partialTick)`.
    pub(crate) fn angle_at(&self, partial_tick: f32) -> f32 {
        let time = self.clamped_time - self.countdown + partial_tick;
        if time >= self.clamped_time {
            return self.target_stopping_point;
        }
        let normalized = time / self.clamped_time;
        let lerp = (1.0 - normalized).powf(SMOOTHING);
        self.target_stopping_point + (self.angle_offset() + normalized * self.scaled_offset) * lerp
    }

    /// `getSpeed`.
    pub(crate) fn speed(&self) -> f32 {
        self.speed_at(0.0)
    }

    /// `getSpeed(partialTick)`.
    pub(crate) fn speed_at(&self, partial_tick: f32) -> f32 {
        let time = self.clamped_time - self.countdown + partial_tick;
        if time >= self.clamped_time {
            return 0.0;
        }
        let normalized = time / self.clamped_time;
        let derivative = (1.0 - normalized).powf(SMOOTHING - 1.0);
        (self.linear_distance - (1.0 + SMOOTHING) * normalized * self.scaled_offset) * derivative
            / self.clamped_time
    }

    /// `serializeIntoNBT`.
    pub(crate) fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_float("CurrentTime", self.countdown);
        nbt.put_float("DisassemblyTimerTotal", self.max_time);
        nbt.put_int(
            "Symmetry",
            match self.symmetry_angle as i32 {
                90 => 2,
                180 => 1,
                _ => 0,
            },
        );
        nbt.put_float("InitialSlowdownAngle", self.initial_angle);
        nbt.put_float("InitialSlowdownVelocity", self.initial_velocity);
    }

    /// `deserializeFromNBT`: the constants come back from what was saved,
    /// the countdown stays where it was.
    pub(crate) fn read_nbt(nbt: &NbtCompound) -> Option<Self> {
        let mut slowdown = Self {
            countdown: nbt.get_float("CurrentTime").unwrap_or(0.0),
            max_time: nbt.get_float("DisassemblyTimerTotal").unwrap_or(0.0),
            symmetry_angle: match nbt.get_int("Symmetry") {
                Some(2) => 90.0,
                Some(1) => 180.0,
                Some(0) => 360.0,
                _ => return None,
            },
            initial_angle: nbt.get_float("InitialSlowdownAngle").unwrap_or(0.0),
            initial_velocity: nbt.get_float("InitialSlowdownVelocity").unwrap_or(0.0),
            ..Self::default()
        };
        if slowdown.max_time <= 0.0 {
            return None;
        }
        slowdown.generate_constants();
        slowdown.clamp_velocity();
        Some(slowdown)
    }

    /// `getCountdown` over `getMaxTime`: how much of the slowdown is left.
    fn progress(&self) -> f32 {
        if self.max_time <= 0.0 {
            return 0.0;
        }
        self.countdown / self.max_time
    }
}

/// Aeronautics' `PropellerBearingBlockEntity`, and its gyroscopic kind:
/// a bearing whose sails push the sub-level it stands on.
pub struct PropellerBearingBlockEntity {
    position: BlockPos,
    gyroscopic: bool,
    kinetic: KineticCell,
    /// `angle`, in degrees.
    angle: Mutex<f32>,
    /// `rotationSpeed`, in degrees a tick.
    rotation_speed: Mutex<f32>,
    running: AtomicBool,
    assemble_next_tick: AtomicBool,
    /// The scroll option `ThrustDirection`: 0 `RIGHT_HANDED`, 1 `LEFT_HANDED`.
    thrust_direction: Mutex<i32>,
    /// `movedContraption`.
    contraption: Mutex<Option<Arc<ControlledContraptionEntity>>>,
    /// `lastException`, as its message.
    last_exception: Mutex<Option<String>>,
    sync_countdown: AtomicU32,
    /// `totalSailPower`.
    sail_power: Mutex<f32>,
    /// `disassemblySlowdown`.
    slowing_down: AtomicBool,
    slowdown: Mutex<Slowdown>,
    /// The gyroscopic bearing's `tiltVector`, in its block's frame.
    tilt: Mutex<Vector3<f64>>,
    /// The gyroscopic bearing's `powered`.
    powered: AtomicBool,
}

impl PropellerBearingBlockEntity {
    #[must_use]
    pub fn new(gyroscopic: bool, position: BlockPos) -> Self {
        Self {
            position,
            gyroscopic,
            kinetic: Mutex::new(KineticData::default()),
            angle: Mutex::new(0.0),
            rotation_speed: Mutex::new(0.0),
            running: AtomicBool::new(false),
            assemble_next_tick: AtomicBool::new(false),
            thrust_direction: Mutex::new(0),
            contraption: Mutex::new(None),
            last_exception: Mutex::new(None),
            sync_countdown: AtomicU32::new(0),
            sail_power: Mutex::new(0.0),
            slowing_down: AtomicBool::new(false),
            slowdown: Mutex::new(Slowdown::default()),
            tilt: Mutex::new(Vector3::new(0.0, 1.0, 0.0)),
            powered: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(gyroscopic: bool, nbt: &NbtCompound, position: BlockPos) -> Self {
        let bearing = Self::new(gyroscopic, position);
        *bearing.lock_kinetic() = kinetics::read_nbt(nbt);
        *bearing
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("Angle").unwrap_or(0.0);
        *bearing
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_float("RotationSpeed").unwrap_or(0.0);
        *bearing
            .thrust_direction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_int("ScrollValue").unwrap_or(0);
        bearing.powered.store(
            nbt.get_bool("IsPowered").unwrap_or(false),
            Ordering::Relaxed,
        );
        // A running bearing waits for its sails, an entity that is loaded
        // with its chunk and finds the bearing again.
        bearing
            .running
            .store(nbt.get_bool("Running").unwrap_or(false), Ordering::Relaxed);
        *bearing
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            super::read_assembly_exception(nbt);
        if nbt.get_bool("DisassemblySlowdown").unwrap_or(false) {
            let mut slowdown = Slowdown {
                countdown: nbt.get_float("CurrentTime").unwrap_or(0.0),
                max_time: nbt.get_float("DisassemblyTimerTotal").unwrap_or(0.0),
                symmetry_angle: match nbt.get_int("Symmetry").unwrap_or(0) {
                    2 => 90.0,
                    1 => 180.0,
                    _ => 360.0,
                },
                initial_angle: nbt.get_float("InitialSlowdownAngle").unwrap_or(0.0),
                initial_velocity: nbt.get_float("InitialSlowdownVelocity").unwrap_or(0.0),
                ..Slowdown::default()
            };
            if slowdown.max_time > 0.0 {
                slowdown.generate_constants();
                slowdown.clamp_velocity();
                *bearing
                    .slowdown
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = slowdown;
                bearing.slowing_down.store(true, Ordering::Relaxed);
            }
        }
        bearing
    }

    /// `attach`: a contraption that found its bearing again is held and
    /// turned from here on.
    fn attach(&self, world: &Arc<World>, contraption: &Arc<ControlledContraptionEntity>) {
        if contraption.kind() != ContraptionKind::PropellerBearing {
            return;
        }
        let Some(facing) = self.facing(world) else {
            return;
        };
        let anchor = self.position.offset(facing.to_offset());
        *self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(contraption));
        contraption.set_position(anchor.0.to_f64());
        self.running.store(true, Ordering::Relaxed);
        self.find_sails();
        self.tell(world);
    }

    fn lock_kinetic(&self) -> std::sync::MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn contraption(&self) -> Option<Arc<ControlledContraptionEntity>> {
        self.contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The `aeronautics:propeller_bearing_contraption` this bearing turns,
    /// while it runs.
    #[must_use]
    pub fn held_contraption(&self) -> Option<Arc<ControlledContraptionEntity>> {
        self.contraption()
    }

    fn facing(&self, world: &Arc<World>) -> Option<BlockDirection> {
        facing(world.get_block_state_id(&self.position))
    }

    /// `isRunning`.
    #[must_use]
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn angle(&self) -> f32 {
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rotation_speed(&self) -> f32 {
        *self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getClampedRotationRate`: while slowing down, no faster than it
    /// started, and never the other way.
    fn clamped_rotation_rate(&self) -> f32 {
        let rate = self.rotation_speed();
        if !self.slowing_down.load(Ordering::Relaxed) {
            return rate;
        }
        let slowdown = self
            .slowdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rate.clamp(
            slowdown.initial_velocity.min(0.0),
            slowdown.initial_velocity.max(0.0),
        )
    }

    /// `getDirectionIndependentSpeed`.
    fn direction_independent_speed(&self, world: &Arc<World>) -> f32 {
        let step = self.facing(world).map_or(1, |facing| {
            let offset = facing.to_offset();
            offset.x + offset.y + offset.z
        });
        let reversed = *self
            .thrust_direction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == 1;
        step as f32
            * self.clamped_rotation_rate()
            * (10.0 / 3.0)
            * if reversed { -1.0 } else { 1.0 }
    }

    fn sail_power(&self) -> f32 {
        *self
            .sail_power
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `updateRotationSpeed`: the blades follow the network's speed, the
    /// slower the more sails there are.
    fn update_rotation_speed(&self) {
        let data = self.lock_kinetic();
        let next = if data.speed == 0.0 || data.over_stressed {
            0.0
        } else {
            data.speed * DEGREES_PER_RPM
        };
        drop(data);
        let sail_power = self.sail_power();
        let mut rotation = self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sail_power > 0.0 {
            let lerp = 0.4 / sail_power.sqrt();
            *rotation = rotation.mul_add(1.0 - lerp, next * lerp);
        } else {
            *rotation = next;
        }
    }

    /// `updateSlowdownSpeed`: whether the slowdown has come to its end.
    fn update_slowdown_speed(&self) -> bool {
        let (done, speed, angle) = {
            let mut slowdown = self
                .slowdown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let done = slowdown.step_goal();
            (done, slowdown.speed(), slowdown.angle())
        };
        *self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = speed;
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = angle;
        done
    }

    /// `updateSignal` and `updateTilt`: the gyroscopic bearing's thrust
    /// follows the way its sub-level is tipped, within 12 degrees of the
    /// block's facing, and its facing while powered.
    fn update_tilt(&self, world: &Arc<World>) {
        if !self.gyroscopic {
            return;
        }
        let Some(facing) = self.facing(world) else {
            return;
        };
        let normal = Vector3::new(
            f64::from(facing.to_offset().x),
            f64::from(facing.to_offset().y),
            f64::from(facing.to_offset().z),
        );
        self.powered.store(
            crate::block::blocks::redstone::block_receives_redstone_power(world, &self.position),
            Ordering::Relaxed,
        );
        let target = if self.powered.load(Ordering::Relaxed) {
            normal
        } else {
            world
                .sublevel_orientation_at(&self.position)
                .map_or(normal, |orientation| {
                    // `updateTilt`: up, against the world's gravity, in the
                    // block's frame.
                    let up =
                        crate::world::sublevel::rotate(orientation, Vector3::new(0.0, 1.0, 0.0))
                            .normalize();
                    // `clampIntoCone` at 12 degrees about the normal.
                    let cone = 12f64.to_radians().cos();
                    let dot = up.dot(&normal);
                    let clamped = if dot < cone {
                        (up.sub(&normal) * dot).normalize() * (1.0 - cone * cone).sqrt()
                            + normal * cone
                    } else {
                        up
                    };
                    let speed = f64::from(self.lock_kinetic().speed.abs());
                    let mut leave = f64::from(u8::from(self.running()));
                    if speed < 1.0 {
                        leave *= speed;
                    }
                    if self.slowing_down.load(Ordering::Relaxed) {
                        leave *= f64::from(
                            self.slowdown
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .progress(),
                        );
                    }
                    clamped * leave + normal * (1.0 - leave)
                })
        };
        let mut tilt = self
            .tilt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // `setTilt`'s `maxStep` of 0.05 a tick, towards the target.
        let difference = target.sub(&tilt);
        let step = difference.length();
        if step > 0.05 {
            *tilt += difference * (0.05 / step);
        } else {
            *tilt = target;
        }
    }

    /// `assemble`: gathers the sails before the bearing into an
    /// `aeronautics:propeller_bearing_contraption` and counts them.
    fn assemble(&self, world: &Arc<World>) {
        let Some(facing) = self.facing(world) else {
            return;
        };
        let anchor = self.position.offset(facing.to_offset());
        let assembled = gather::search(world, anchor.0, self.position.0).and_then(|gathered| {
            gathered.map_or(Ok(None), |gathered| {
                ControlledContraptionEntity::assemble_kind(
                    world,
                    self.position,
                    anchor,
                    facing,
                    &gathered,
                    MIN_PROPELLER_SAILS,
                    ContraptionKind::PropellerBearing,
                )
            })
        });
        let exception = match assembled {
            Ok(Some(entity)) => {
                *self
                    .contraption
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(entity);
                None
            }
            Ok(None) => None,
            Err(message) => Some(message),
        };
        let failed = exception.is_some() || self.contraption().is_none();
        *self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = exception;
        if failed {
            self.tell(world);
            return;
        }
        play_named_sound(
            world,
            "create:contraption_assemble",
            pumpkin_data::sound::SoundCategory::Blocks,
            &self.position.0.to_f64(),
            1.0,
            1.0,
            None,
        );
        self.running.store(true, Ordering::Relaxed);
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        *self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        self.find_sails();
        self.tell(world);
    }

    /// `findSails`: the sails of the contraption, as thrust and stress.
    fn find_sails(&self) {
        *self
            .sail_power
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self
            .contraption()
            .map_or(0.0, |contraption| contraption.sail_blocks() as f32);
    }

    /// `disassemble`: the contraption is placed where it stands.
    fn disassemble(&self, world: &Arc<World>) {
        let contraption = self
            .contraption
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if !self.running() && contraption.is_none() {
            return;
        }
        *self
            .angle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        *self
            .rotation_speed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        self.slowing_down.store(false, Ordering::Relaxed);
        self.find_sails();
        if let Some(entity) = contraption {
            entity.set_angle(0.0);
            entity.disassemble(world);
            play_named_sound(
                world,
                "create:contraption_disassemble",
                pumpkin_data::sound::SoundCategory::Blocks,
                &self.position.0.to_f64(),
                1.0,
                1.0,
                None,
            );
        }
        self.running.store(false, Ordering::Relaxed);
        self.assemble_next_tick.store(false, Ordering::Relaxed);
        self.tell(world);
    }

    /// `startDisassemblySlowdown`: the propeller winds down to where its
    /// sails look the same, then is placed.
    fn start_slowdown(&self) {
        if self.slowing_down.load(Ordering::Relaxed) || self.contraption().is_none() {
            return;
        }
        let symmetry = self
            .contraption()
            .map_or(360.0, |contraption| contraption.symmetry_angle());
        self.slowdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generate(
                1.0 + SLOWDOWN_SCALE * self.sail_power().sqrt(),
                self.angle(),
                self.rotation_speed(),
                symmetry,
            );
        self.slowing_down.store(true, Ordering::Relaxed);
    }

    /// `applyRotation`.
    fn apply_rotation(&self, world: &Arc<World>, contraption: &ControlledContraptionEntity) {
        contraption.set_angle(self.angle());
        if let Some(facing) = self.facing(world) {
            contraption.set_rotation_axis(facing.to_axis());
        }
    }

    fn tell(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `isAttachedTo`.
    fn holds(&self, contraption: &ControlledContraptionEntity) -> bool {
        self.contraption()
            .is_some_and(|held| std::ptr::eq(Arc::as_ptr(&held), std::ptr::from_ref(contraption)))
    }
}

impl Propeller for PropellerBearingBlockEntity {
    fn thrust(&self, world: &Arc<World>) -> f64 {
        f64::from(self.sail_power()).powf(1.5)
            * f64::from(self.direction_independent_speed(world))
            * BEARING_THRUST
    }

    fn airflow(&self, world: &Arc<World>) -> f64 {
        f64::from(self.sail_power()).sqrt()
            * f64::from(self.direction_independent_speed(world))
            * BEARING_AIRFLOW
    }

    fn active(&self) -> bool {
        self.rotation_speed().abs() > 0.01 && self.contraption().is_some()
    }

    fn thrust_direction(&self, world: &Arc<World>) -> Vector3<f64> {
        if !self.gyroscopic {
            let facing = self.facing(world).unwrap_or(BlockDirection::Up);
            return Vector3::new(
                f64::from(facing.to_offset().x),
                f64::from(facing.to_offset().y),
                f64::from(facing.to_offset().z),
            );
        }
        *self
            .tilt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `findSails`' layers: one ring of sails per distance along the way it
    /// faces, as far out as the sails reach.
    fn layers(&self) -> Vec<(f64, f64)> {
        self.contraption()
            .map_or_else(Vec::new, |contraption| contraption.sail_layers())
    }

    fn position(&self) -> BlockPos {
        self.position
    }
}

/// `ClockworkBearingBlockEntity.isAttachedTo`'s question for a propeller
/// bearing.
pub(super) fn holds(entity: &dyn BlockEntity, contraption: &ControlledContraptionEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<PropellerBearingBlockEntity>()
        .is_some_and(|bearing| bearing.holds(contraption))
}

/// `IControlContraption`: a propeller bearing, gyroscopic or not.
pub(super) fn is_controller(entity: &dyn BlockEntity) -> bool {
    entity
        .as_any()
        .downcast_ref::<PropellerBearingBlockEntity>()
        .is_some()
}

/// `IControlContraption.attach` for a propeller bearing's block entity.
pub(super) fn attach(
    world: &Arc<World>,
    entity: &dyn BlockEntity,
    contraption: &Arc<ControlledContraptionEntity>,
) {
    if let Some(bearing) = entity
        .as_any()
        .downcast_ref::<PropellerBearingBlockEntity>()
    {
        bearing.attach(world, contraption);
    }
}

/// The propeller behind `entity`, in the thrust's terms.
#[must_use]
pub(crate) fn propeller_of(entity: &Arc<dyn BlockEntity>) -> Option<&dyn Propeller> {
    let any = entity.as_any();
    if let Some(small) = any.downcast_ref::<PropellerBlockEntity>() {
        return Some(small);
    }
    any.downcast_ref::<PropellerBearingBlockEntity>()
        .map(|bearing| bearing as &dyn Propeller)
}

impl KineticEntity for PropellerBearingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `calculateStressApplied`: each sail costs, and nothing while it
    /// winds down.
    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        if !self.running() || self.slowing_down.load(Ordering::Relaxed) {
            return 0.0;
        }
        self.sail_power().max(MIN_CHARGED_SAILS) * BEARING_IMPACT
    }

    /// `onSpeedChanged`: the bearing assembles next tick, and a contraption
    /// whose network turned the other way is stopped at a whole angle.
    fn speed_changed(&self, world: &Arc<World>, previous: f32) {
        self.assemble_next_tick.store(true, Ordering::Relaxed);
        let current = kinetics::data_at(world, &self.position).map_or(0.0, |data| data.speed);
        if let Some(contraption) = self.contraption()
            && previous != 0.0
            && previous.signum() != current.signum()
        {
            if !contraption.is_stalled() {
                let mut angle = self
                    .angle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *angle = angle.round();
                drop(angle);
                self.apply_rotation(world, &contraption);
            }
            contraption.stop(world);
        }
    }
}

impl BlockEntity for PropellerBearingBlockEntity {
    /// `PropellerBearingBlockEntity.tick`.
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        // `MechanicalBearingBlockEntity.tick` with `ROTATE_NEVER_PLACE`: a
        // running propeller stays assembled when its network stops, until
        // it is clicked; only without a contraption does it let go.
        let stopped = kinetics::data_at(world, &self.position)
            .is_none_or(|data| data.speed == 0.0 || data.over_stressed);
        if self.assemble_next_tick.swap(false, Ordering::Relaxed) {
            if self.running() {
                if stopped && self.contraption().is_none() {
                    self.disassemble(world);
                    return;
                }
            } else if !stopped {
                self.assemble(world);
            }
        }
        if self
            .contraption()
            .is_some_and(|contraption| contraption.get_entity().is_removed())
        {
            *self
                .contraption
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        self.update_tilt(world);
        if self.contraption().is_none() {
            if !self.running() {
                *self
                    .angle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
                *self
                    .rotation_speed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
                self.slowing_down.store(false, Ordering::Relaxed);
            }
            return;
        }
        if self.slowing_down.load(Ordering::Relaxed) {
            if self.update_slowdown_speed() {
                self.disassemble(world);
                return;
            }
        } else {
            self.update_rotation_speed();
            // `MechanicalBearingBlockEntity.tick`: the angle follows the
            // speed, unless an actor stalled the contraption.
            if !self
                .contraption()
                .is_some_and(|contraption| contraption.is_stalled())
            {
                let speed = self.rotation_speed();
                let mut angle = self
                    .angle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *angle = (*angle + speed) % 360.0;
            }
        }
        if let Some(contraption) = self.contraption() {
            self.apply_rotation(world, &contraption);
        }
        // `lazyTick`: every 3 ticks clients hear the angle.
        if self.sync_countdown.fetch_add(1, Ordering::Relaxed) >= SYNC_TICKS - 1 {
            self.sync_countdown.store(0, Ordering::Relaxed);
            self.tell(world);
        }
    }

    /// `remove`: a bearing taken away places its contraption immediately.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.disassemble(world);
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    /// `write`: what the client's `PropellerBearingBlockEntity.read` reads.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("Running", self.running());
        nbt.put_float("Angle", self.angle());
        nbt.put_float("RotationSpeed", self.rotation_speed());
        nbt.put_int(
            "ScrollValue",
            *self
                .thrust_direction
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if self.gyroscopic {
            nbt.put_bool("IsPowered", self.powered.load(Ordering::Relaxed));
        }
        let slowing = self.slowing_down.load(Ordering::Relaxed);
        nbt.put_bool("DisassemblySlowdown", slowing);
        if slowing {
            let slowdown = self
                .slowdown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            nbt.put_float("CurrentTime", slowdown.countdown);
            nbt.put_float("DisassemblyTimerTotal", slowdown.max_time);
            nbt.put_int(
                "Symmetry",
                match slowdown.symmetry_angle as i32 {
                    90 => 2,
                    180 => 1,
                    _ => 0,
                },
            );
            nbt.put_float("InitialSlowdownAngle", slowdown.initial_angle);
            nbt.put_float("InitialSlowdownVelocity", slowdown.initial_velocity);
        }
        let exc = self
            .last_exception
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        super::write_assembly_exception(nbt, exc.as_deref());
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(false, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        if self.gyroscopic {
            GYROSCOPIC_PROPELLER_BEARING
        } else {
            PROPELLER_BEARING
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn use_bearing_with_item(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    let Some(entity) = args.world.get_block_entity(args.position) else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    let Some(bearing) = entity
        .as_any()
        .downcast_ref::<PropellerBearingBlockEntity>()
    else {
        return BlockActionResult::PassToDefaultBlockAction;
    };
    if wrench::is_wrench(args.item_stack) {
        let result = wrench::use_on(args);
        if result == BlockActionResult::Success {
            bearing.disassemble(args.world);
        }
        return result;
    }
    if !args.player.may_build()
        || args.player.get_entity().is_sneaking()
        || !args.item_stack.is_empty()
    {
        return BlockActionResult::Fail;
    }
    if bearing.running() {
        bearing.start_slowdown();
        bearing.tell(args.world);
    } else {
        bearing.assemble_next_tick.store(true, Ordering::Relaxed);
    }
    BlockActionResult::Success
}

fn set_bearing_value(args: &SetValueSettingsArgs<'_>) {
    if args.behaviour != 0 {
        return;
    }
    let Some(entity) = args.world.get_block_entity(args.position) else {
        return;
    };
    let Some(bearing) = entity
        .as_any()
        .downcast_ref::<PropellerBearingBlockEntity>()
    else {
        return;
    };
    *bearing
        .thrust_direction
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = args.settings.value;
    bearing.tell(args.world);
    feedback_sound(args.world, args.position);
}

/// Aeronautics' `BasePropellerBlock`: the wooden and andesite propellers
/// (`SMART` false) and the smart propeller.
pub struct PropellerBlock<const SMART: bool>;

impl<const SMART: bool> BlockMetadata for PropellerBlock<SMART> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "aeronautics",
            if SMART {
                &[SMART_PROPELLER]
            } else {
                &[WOODEN_PROPELLER, ANDESITE_PROPELLER]
            },
        )
    }
}

impl<const SMART: bool> BlockBehaviour for PropellerBlock<SMART> {
    /// `BasePropellerBlock.getStateForPlacement` (`SmartPropellerBlock`'s
    /// swaps the axis): towards the shaft beside it, else the way the player
    /// looks, the other way round when they sneak.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let sneaking = args.player.get_entity().is_sneaking();
        let preferred = kinetics::blocks::preferred_facing(args.world, args.position)
            .unwrap_or(args.direction.opposite());
        let facing = if sneaking {
            preferred
        } else {
            preferred.opposite()
        };
        if SMART {
            // `HorizontalAxisKineticBlock.getStateForPlacement`: along the
            // face's axis, or the player's; then the other axis, and
            // `ceiling` from a click on the underside.
            let axis = if preferred.is_horizontal() {
                preferred.to_axis()
            } else {
                args.player
                    .get_entity()
                    .get_horizontal_facing()
                    .to_block_direction()
                    .to_axis()
            };
            let axis = if axis == pumpkin_data::block_properties::Axis::X {
                "z"
            } else {
                "x"
            };
            return with(args.block, args.block.default_state.id, "axis", axis)
                .and_then(|state| {
                    with(
                        args.block,
                        state,
                        "ceiling",
                        if args.direction == BlockDirection::Down {
                            "true"
                        } else {
                            "false"
                        },
                    )
                })
                .unwrap_or(args.block.default_state.id);
        }
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing),
        )
        .unwrap_or(args.block.default_state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `onWrenched`: a wrench on the blades' side flips `reversed`; from
    /// behind, the block turns like any other.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if !wrench::is_wrench(args.item_stack) {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let state = args.world.get_block_state_id(args.position);
        let blades_side = if SMART {
            Some(if mods::state_prop(state, "ceiling") == Some("true") {
                BlockDirection::Down
            } else {
                BlockDirection::Up
            })
        } else {
            facing(state)
        };
        // The dot product makes wrenching the blades forgiving: a use
        // towards the way they face counts.
        let towards = blades_side.is_some_and(|side| {
            if *args.hit.face == side {
                return true;
            }
            let offset = side.to_offset();
            let cursor = args
                .hit
                .cursor_pos
                .to_f64()
                .sub(&Vector3::new(0.5, 0.5, 0.5));
            cursor.dot(&Vector3::new(
                f64::from(offset.x),
                f64::from(offset.y),
                f64::from(offset.z),
            )) > 0.0
        });
        if towards {
            let reversed = mods::state_prop(state, "reversed") != Some("true");
            if let Some(next) = with(
                args.block,
                state,
                "reversed",
                if reversed { "true" } else { "false" },
            ) {
                args.world
                    .set_block_state(args.position, next, BlockFlags::NOTIFY_ALL);
                kinetics::reset(args.world, args.position);
            }
            wrench::rotate_sound(args.world, args.position);
            return BlockActionResult::Success;
        }
        wrench::use_on(&args)
    }
}

/// Aeronautics' `PropellerBearingBlock` and `GyroscopicPropellerBearingBlock`.
pub struct PropellerBearingBlock<const GYROSCOPIC: bool>;

impl<const GYROSCOPIC: bool> BlockMetadata for PropellerBearingBlock<GYROSCOPIC> {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks(
            "aeronautics",
            &[if GYROSCOPIC {
                GYROSCOPIC_PROPELLER_BEARING
            } else {
                PROPELLER_BEARING
            }],
        )
    }
}

impl<const GYROSCOPIC: bool> BlockBehaviour for PropellerBearingBlock<GYROSCOPIC> {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        kinetics::blocks::directional_kinetic_on(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    /// `useItemOn`: an empty hand assembles, or starts the slowdown; the
    /// wrench takes the contraption down.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_bearing_with_item(&args)
    }

    /// The value box picks the thrust direction: `RIGHT_HANDED` pulls when
    /// turning clockwise, `LEFT_HANDED` pushes.
    fn set_value_settings(&self, args: SetValueSettingsArgs<'_>) {
        set_bearing_value(&args);
    }
}

#[cfg(test)]
mod tests {
    use super::{SMOOTHING, Slowdown};

    #[test]
    fn a_slowdown_ends_where_its_sails_look_the_same() {
        let mut slowdown = Slowdown::default();
        slowdown.generate(10.0, 20.0, 6.0, 90.0);
        assert!((slowdown.target_stopping_point % 90.0).abs() < f32::EPSILON);
        let mut time = 0.0;
        while time + 1.0 < slowdown.clamped_time {
            slowdown.countdown -= 1.0;
            time += 1.0;
        }
        slowdown.countdown = 0.0;
        assert_eq!(slowdown.angle(), slowdown.target_stopping_point);
        assert_eq!(slowdown.speed(), 0.0);
        assert!((SMOOTHING - 2.5).abs() < f32::EPSILON);
    }
}
