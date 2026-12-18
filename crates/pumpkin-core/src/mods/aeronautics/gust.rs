//! Aeronautics' gust: what a leaking balloon gives its craft, a recoil for
//! a few ticks, and the puff the client draws at the hole.
//!
//! Ported from `A:content.blocks.hot_air.gust` (Create: Aeronautics for
//! 1.21.1, MIT licensed).

use std::any::Any;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::living::LivingEntity;
use crate::entity::{Entity, EntityBase};
use crate::server::Server;
use crate::world::World;

/// The gust's entity type, as the clients name it.
pub const GUST: &str = "aeronautics:gust";

/// `GustEntity.tick`: the recoil of one tick, in impulses.
const IMPULSE: f32 = 3.0;
/// How many ticks the recoil works: the entity goes on the sixth.
const TICKS: i32 = 5;

/// Aeronautics' `GustEntity`, at the hole it comes out of.
pub struct GustEntity {
    entity: Entity,
    /// The sub-level the gust pushes, while it lasts.
    sublevel: Mutex<Option<u32>>,
    /// `(x, y, z, w)`: the way the gust blows, as `Direction.getRotation`
    /// of its direction.
    orientation: Mutex<[f32; 4]>,
    ticks: AtomicI32,
}

impl GustEntity {
    /// `GustEntity.addGust`: a gust at the centre of the parked cell `at`,
    /// out of the sub-level `sublevel`, blowing `outward` in its frame.
    pub fn spawn(
        world: &Arc<World>,
        sublevel: u32,
        at: Vector3<f64>,
        outward: [i32; 3],
    ) -> Option<Arc<Self>> {
        let entity_type = EntityType::from_name(GUST)?;
        let entity = Entity::new(Arc::clone(world), at, entity_type);
        entity.no_physics.store(true, Ordering::Relaxed);
        let gust = Arc::new(Self {
            entity,
            sublevel: Mutex::new(Some(sublevel)),
            orientation: Mutex::new(rotation_of(outward)),
            ticks: AtomicI32::new(0),
        });
        world.spawn_entity(gust.clone());
        Some(gust)
    }

    /// The gust behind an entity loaded from its NBT: it lasts out where it
    /// was saved.
    pub(crate) fn from_entity(entity: Entity) -> Arc<Self> {
        entity.no_physics.store(true, Ordering::Relaxed);
        Arc::new(Self {
            entity,
            sublevel: Mutex::new(None),
            orientation: Mutex::new([0.0, 0.0, 0.0, 1.0]),
            ticks: AtomicI32::new(TICKS),
        })
    }
}

/// `Direction.getRotation`: the quaternion that turns the way up into
/// `direction`.
fn rotation_of(direction: [i32; 3]) -> [f32; 4] {
    let quarter = std::f32::consts::FRAC_PI_2;
    let (x, y, z) = match direction {
        [0, -1, 0] => return axis(0, std::f32::consts::PI),
        [0, 0, -1] => (quarter, 0.0, std::f32::consts::PI),
        [0, 0, 1] => return axis(0, quarter),
        [-1, 0, 0] => (quarter, 0.0, quarter),
        [1, 0, 0] => (quarter, 0.0, -quarter),
        _ => return [0.0, 0.0, 0.0, 1.0],
    };
    // `rotationXYZ(x, y, z)`: about X, then Y, then Z.
    let product = multiply(&axis(0, x), &axis(1, y));
    multiply(&product, &axis(2, z))
}

/// A turn of `angle` about the axis `axis`.
fn axis(axis: usize, angle: f32) -> [f32; 4] {
    let (sin, cos) = (angle * 0.5).sin_cos();
    let mut quaternion = [0.0; 4];
    quaternion[axis] = sin;
    quaternion[3] = cos;
    quaternion
}

/// `Quaternionf.mul`: `a` followed by `b`.
fn multiply(a: &[f32; 4], b: &[f32; 4]) -> [f32; 4] {
    let [x1, y1, z1, w1] = *a;
    let [x2, y2, z2, w2] = *b;
    [
        w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2,
        w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2,
        w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2,
        w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2,
    ]
}

/// A quaternion `(x, y, z, w)` turning `vector`.
fn rotate(quaternion: [f32; 4], vector: Vector3<f64>) -> Vector3<f64> {
    let [x, y, z, w] = quaternion.map(f64::from);
    let turn = Vector3::new(x, y, z);
    let cross = turn.cross(&vector) * 2.0;
    vector + cross * w + turn.cross(&cross)
}

impl EntityBase for GustEntity {
    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn Any {
        self
    }

    /// `GustEntity.tick`: the craft is pushed from the hole for five ticks,
    /// then the gust is gone.
    fn tick(&self, _caller: &dyn EntityBase, _server: &Server) {
        let ticks = self.ticks.fetch_add(1, Ordering::Relaxed) + 1;
        let sublevel = *self
            .sublevel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let orientation = *self
            .orientation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let (Some(id), true) = (sublevel, ticks <= TICKS) {
            let world = self.entity.world.load();
            let at = self.entity.pos.load();
            let mut manager = world
                .sublevels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The recoil: away from the hole the gas leaves, in the frame
            // of the blocks, turned as the sub-level is.
            let local = rotate(orientation, Vector3::new(0.0, 1.0, 0.0)) * f64::from(IMPULSE);
            let impulse = manager
                .orientation_of(id)
                .map_or(local, |turn| crate::world::sublevel::rotate(turn, local));
            manager.shove(
                id,
                [at.x as f32, at.y as f32, at.z as f32],
                [impulse.x as f32, impulse.y as f32, impulse.z as f32],
            );
        }
        if ticks > TICKS {
            self.entity.remove();
        }
    }

    fn is_pushable(&self) -> bool {
        false
    }

    fn is_pushed_by_fluids(&self) -> bool {
        false
    }

    fn is_immune_to_explosion(&self) -> bool {
        true
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        _amount: f32,
        _damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        _source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        false
    }

    fn interact(
        &self,
        _player: &Arc<crate::entity::player::Player>,
        _item_stack: &mut pumpkin_data::item_stack::ItemStack,
    ) -> bool {
        false
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        // `SableNBTUtils.writeQuaternion` under `GustOrientation`.
        let orientation = *self
            .orientation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut saved = NbtCompound::new();
        for (key, value) in ["x", "y", "z", "w"].iter().zip(orientation) {
            saved.put_double(key, f64::from(value));
        }
        nbt.put_compound("GustOrientation", saved);
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        if let Some(saved) = nbt.get_compound("GustOrientation") {
            *self
                .orientation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = [
                saved.get_double("x").unwrap_or(0.0) as f32,
                saved.get_double("y").unwrap_or(0.0) as f32,
                saved.get_double("z").unwrap_or(0.0) as f32,
                saved.get_double("w").unwrap_or(1.0) as f32,
            ];
        }
    }

    /// `writeSpawnData`: `AdvancedAddEntityPayload` with the orientation as
    /// `SableBufferUtils.write` has it, four floats.
    fn neoforge_spawn_data(&self) -> Option<Vec<u8>> {
        let orientation = *self
            .orientation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut data = Vec::new();
        data.write_var_int(&VarInt(self.entity.entity_id)).ok()?;
        data.write_var_int(&VarInt(16)).ok()?;
        for value in orientation {
            data.extend_from_slice(&value.to_be_bytes());
        }
        Some(data)
    }

    fn send_bedrock_spawn_packet(&self, _client: &crate::net::bedrock::BedrockClient) {
        // Bedrock has no mods to carry the gust.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1.0e-5
    }

    #[test]
    fn the_gust_orientation_turns_up_into_its_direction() {
        for direction in [
            [1, 0, 0],
            [-1, 0, 0],
            [0, 1, 0],
            [0, -1, 0],
            [0, 0, 1],
            [0, 0, -1],
        ] {
            let turned = rotate(rotation_of(direction), Vector3::new(0.0, 1.0, 0.0));
            assert!(
                close(turned.x, f64::from(direction[0]))
                    && close(turned.y, f64::from(direction[1]))
                    && close(turned.z, f64::from(direction[2])),
                "{direction:?} turned up into {turned:?}"
            );
        }
        // Vanilla's values: SOUTH is a quarter about X, NORTH the same
        // quarter about X with half a turn about Z on top.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let south = rotation_of([0, 0, 1]);
        assert!((south[0] - half).abs() < 1.0e-6 && (south[3] - half).abs() < 1.0e-6);
        let north = rotation_of([0, 0, -1]);
        assert!(
            north[0].abs() < 1.0e-6
                && (north[1] + half).abs() < 1.0e-6
                && (north[2] - half).abs() < 1.0e-6
                && north[3].abs() < 1.0e-6
        );
    }
}
