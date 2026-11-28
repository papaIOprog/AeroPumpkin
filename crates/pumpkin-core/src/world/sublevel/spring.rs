//! The springs on sub-levels: what the physics is fed every tick, and
//! how a spring finds its other end again once either has moved.

use std::sync::Arc;

use pumpkin_data::BlockDirection;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CBlockEntityData;
use pumpkin_sublevel::{Spring, SpringEnd, SpringSize};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use uuid::Uuid;

use super::{SubLevelManager, World, find_player, send_packet};
use crate::block::entities::BlockEntity;
use crate::mods::simulated::directional_axis::facing;
use crate::mods::simulated::spring::{self, Size, SpringBlockEntity};

/// The springs of one tick: those on sub-levels, as the physics takes
/// them, and all in the plotyard, whose tick nobody else runs.
#[derive(Default)]
pub(super) struct Springs {
    pub links: Vec<Spring>,
    /// The springs `links` were made from, in that order.
    fed: Vec<Arc<dyn BlockEntity>>,
    /// Every spring parked in the plotyard, `fed` included.
    parked: Vec<Arc<dyn BlockEntity>>,
}

impl World {
    /// The spring at `position`, if any: a block entity of Simulated's
    /// spring, wherever it is.
    #[must_use]
    pub fn spring_at(&self, position: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
        self.get_block_entity(position)
            .filter(|entity| SpringBlockEntity::of(entity).is_some())
    }

    /// `Sable.HELPER.distanceSquaredWithSubLevels`: the squared distance
    /// between the middles of two blocks, each taken where its sub-level
    /// shows it.
    #[must_use]
    pub fn apart(&self, first: &BlockPos, second: &BlockPos) -> f64 {
        let manager = self.lock_sublevels();
        let shown = |block: &BlockPos| {
            manager
                .parked_to_world(block.to_centered_f64())
                .unwrap_or_else(|| block.to_centered_f64())
        };
        (shown(first) - shown(second)).length_squared()
    }

    /// The uuid the clients know the sub-level parked over `position` by.
    #[must_use]
    pub fn sublevel_uuid_at(&self, position: &BlockPos) -> Option<Uuid> {
        self.lock_sublevels().uuid_at(position)
    }

    /// `SpringBlockEntity.tick`'s check that the chunks around the spring's
    /// other end are there.
    #[must_use]
    pub fn spring_partner_loaded(&self, position: &BlockPos) -> bool {
        let manager = self.lock_sublevels();
        area_loaded(&manager, &self.level, position)
    }

    /// `sendData`: tells the clients of what the spring `spring` remembers,
    /// and keeps it with the chunk.
    pub fn sync_spring(&self, spring: &SpringBlockEntity) {
        let mut nbt = NbtCompound::new();
        spring.write_nbt(&mut nbt);
        let position = spring.get_position();
        let mut full = nbt.clone();
        full.put_string("id", spring.resource_location().to_owned());
        full.put_int("x", position.0.x);
        full.put_int("y", position.0.y);
        full.put_int("z", position.0.z);
        self.add_block_entity_nbt(position, &full);
        self.tell_block_entity(position, spring.get_id(), &nbt);
    }

    /// Tells the clients of a block entity's data at `position`: whoever
    /// watches the chunk and, for a parked block, the players tracking its
    /// sub-level, whose view does not reach the plotyard.
    pub(crate) fn tell_block_entity(&self, position: BlockPos, kind: u32, nbt: &NbtCompound) {
        let bytes = pumpkin_nbt::Nbt::from(nbt.clone()).write_unnamed();
        let packet = CBlockEntityData::new(position, VarInt(kind as i32), bytes.as_ref().into());
        self.broadcast_to_chunk(position.chunk_position(), &packet);
        let manager = self.lock_sublevels();
        let Some(id) = manager.containing(&position) else {
            return;
        };
        let players = self.players.load();
        for uuid in manager.tracking_players(id) {
            if let Some(player) = find_player(&players, uuid) {
                send_packet(player, &packet);
            }
        }
    }

    /// `SpringBlock.afterMove`: the spring moved to `position` tells its
    /// other end where it has come.
    pub(super) fn spring_moved(&self, entity: &Arc<dyn BlockEntity>, position: &BlockPos) {
        let Some(spring) = SpringBlockEntity::of(entity) else {
            return;
        };
        let Some((partner_position, _)) = spring.partner() else {
            return;
        };
        let Some(partner) = self.spring_at(&partner_position) else {
            return;
        };
        let Some(partner) = SpringBlockEntity::of(&partner) else {
            return;
        };
        partner.set_partner((*position, self.sublevel_uuid_at(position)));
        self.sync_spring(partner);
    }

    /// The springs the physics takes this tick: `sable$physicsTick` for
    /// every spring on a sub-level whose other end is there to be worked.
    pub(super) fn spring_links(&self) -> Springs {
        let mut springs = Springs::default();
        if !spring::any_loaded() {
            return springs;
        }
        let manager = self.lock_sublevels();
        if manager.is_empty() {
            return springs;
        }
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                let Some(own) = SpringBlockEntity::of(entity) else {
                    continue;
                };
                let position = entity.get_position();
                if !SubLevelManager::is_plot_chunk(position.chunk_position()) {
                    continue;
                }
                springs.parked.push(Arc::clone(entity));
                let Some(sublevel) = manager.containing(&position) else {
                    continue;
                };
                let Some((partner_position, partner_on)) = own.partner() else {
                    continue;
                };
                if !area_loaded(&manager, &self.level, &partner_position) {
                    continue;
                }
                let Some(partner_entity) = self.spring_at(&partner_position) else {
                    continue;
                };
                let Some(partner) = SpringBlockEntity::of(&partner_entity) else {
                    continue;
                };
                if own.ticks_without_partner() != 0 {
                    continue;
                }
                // The partner's sub-level may be gone, as far as the
                // client knows of it or not.
                let partner_sublevel = match partner_on {
                    Some(uuid) => match manager.id_of(uuid) {
                        Some(id) if manager.has(id) => Some(id),
                        _ => continue,
                    },
                    None => None,
                };
                // Of two springs on sub-levels, only the controller works.
                if (partner_sublevel.is_some() && !own.is_controller())
                    || partner_sublevel == Some(sublevel)
                {
                    continue;
                }
                let state = self.get_block_state_id(&position);
                let partner_state = self.get_block_state_id(&partner_position);
                let (Some(points), Some(size), Some(partner_points)) = (
                    facing(state),
                    Size::of(state),
                    facing(partner_state),
                ) else {
                    continue;
                };
                let Some(pivot) = manager.pivot_of(sublevel) else {
                    continue;
                };
                let other = match partner_sublevel {
                    Some(id) => {
                        let Some(partner_pivot) = manager.pivot_of(id) else {
                            continue;
                        };
                        SpringEnd::SubLevel {
                            sublevel: id,
                            centre: seated(partner.centre(partner_points), &partner_pivot),
                            block: seated(partner_position.to_centered_f64(), &partner_pivot),
                            facing: along(partner_points),
                        }
                    }
                    None => SpringEnd::World {
                        block: placed(partner_position.to_centered_f64()),
                        facing: along(partner_points),
                    },
                };
                springs.links.push(Spring {
                    sublevel,
                    centre: seated(own.centre(points), &pivot),
                    facing: along(points),
                    size: match size {
                        Size::Small => SpringSize::Small,
                        Size::Medium => SpringSize::Medium,
                        Size::Large => SpringSize::Large,
                    },
                    // Both ends always keep the same length, so the spring's
                    // own serves where `sable$physicsTick` reads the other's.
                    desired_length: own.desired_length() as f32,
                    snapping_time: own.snapping_time() as f32,
                    other,
                });
                springs.fed.push(Arc::clone(entity));
            }
        }
        springs
    }

    /// What the physics came to of the springs, and `SpringBlockEntity.tick`
    /// for those in the plotyard, where no chunk ticks them.
    pub(super) fn springs_stepped(self: &Arc<Self>, springs: &Springs, snapping: &[f32]) {
        for (entity, time) in springs.fed.iter().zip(snapping) {
            if let Some(spring) = SpringBlockEntity::of(entity) {
                spring.set_snapping_time(f64::from(*time));
            }
        }
        for entity in &springs.parked {
            entity.tick(self);
        }
    }
}

/// A point of a sub-level's plot, in the body's own coordinates.
fn seated(at: Vector3<f64>, pivot: &Vector3<f64>) -> [f32; 3] {
    [
        (at.x - pivot.x) as f32,
        (at.y - pivot.y) as f32,
        (at.z - pivot.z) as f32,
    ]
}

/// A point of the world, as the physics takes it.
const fn placed(at: Vector3<f64>) -> [f32; 3] {
    [at.x as f32, at.y as f32, at.z as f32]
}

/// The way `direction` points, as a unit vector.
fn along(direction: BlockDirection) -> [f32; 3] {
    let offset = direction.to_offset();
    [offset.x as f32, offset.y as f32, offset.z as f32]
}

/// `SimLevelUtil.isAreaActuallyLoaded`: the chunks around `position` are
/// there, or `position` is on a sub-level.
fn area_loaded(
    manager: &SubLevelManager,
    level: &pumpkin_world::level::Level,
    position: &BlockPos,
) -> bool {
    if manager.containing(position).is_some() {
        return true;
    }
    for x in [position.0.x - 1, position.0.x + 1] {
        for z in [position.0.z - 1, position.0.z + 1] {
            if !level.is_chunk_loaded(&Vector2::new(x.div_euclid(16), z.div_euclid(16))) {
                return false;
            }
        }
    }
    true
}
