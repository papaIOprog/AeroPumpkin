//! The magnets on sub-levels and in the world: what pairs the physics is
//! fed every tick.

use std::sync::Arc;

use pumpkin_sublevel::{MagnetEnd, MagnetPair};
use pumpkin_util::math::vector3::Vector3;

use super::{SubLevelManager, World};
use crate::block::entities::BlockEntity;
use crate::mods::simulated::magnet::{self, RedstoneMagnetBlockEntity};

/// `MagnetMap.findNearby` looks a section either way about the magnet, from
/// eight blocks off: everything within these many blocks is found, and
/// `MagnetPair.canConnect` keeps those less than eight apart.
const REACH: f64 = 24.0;

/// A magnet the tick has found: its sub-level, if any, where its block's
/// middle is in the world, and the end the physics takes it as.
struct Found {
    sublevel: Option<u32>,
    at: Vector3<f64>,
    end: MagnetEnd,
}

impl World {
    /// The magnet pairs the physics takes this tick:
    /// `RedstoneMagnetBlockEntity.tick` has every magnet on a sub-level pair
    /// with the magnets within reach that stand elsewhere, on another
    /// sub-level or in the world.
    pub(super) fn magnet_pairs(&self) -> Vec<MagnetPair> {
        let mut pairs = Vec::new();
        if !magnet::any_loaded() {
            return pairs;
        }
        let manager = self.lock_sublevels();
        if manager.is_empty() {
            return pairs;
        }
        let mut found = Vec::new();
        for chunk in &self.block_entities {
            for entity in chunk.value().values() {
                found.extend(found_magnet(&manager, entity, self));
            }
        }
        for (index, first) in found.iter().enumerate() {
            // A magnet in the world finds no one; one on a sub-level finds
            // those that stand elsewhere.
            if first.sublevel.is_none() {
                continue;
            }
            for second in &found[index + 1..] {
                if second.sublevel == first.sublevel || !within_reach(first, second) {
                    continue;
                }
                pairs.push(MagnetPair {
                    first: first.end,
                    second: second.end,
                });
            }
        }
        pairs
    }
}

/// The magnet behind `entity` as the physics takes it: the middle of its
/// block in its sub-level's own frame, and where that is in the world.
fn found_magnet(
    manager: &SubLevelManager,
    entity: &Arc<dyn BlockEntity>,
    world: &World,
) -> Option<Found> {
    let magnet = RedstoneMagnetBlockEntity::of(entity)?;
    let position = entity.get_position();
    let moment = magnet.moment(world.get_block_state_id(&position));
    let centre = position.to_centered_f64();
    Some(match manager.containing(&position) {
        Some(sublevel) => {
            let pivot = manager.pivot_of(sublevel)?;
            Found {
                sublevel: Some(sublevel),
                at: manager.parked_to_world(centre).unwrap_or(centre),
                end: MagnetEnd::SubLevel {
                    sublevel,
                    centre: coords(&centre.sub(&pivot)),
                    moment,
                },
            }
        }
        None => Found {
            sublevel: None,
            at: centre,
            end: MagnetEnd::World {
                centre: coords(&centre),
                moment,
            },
        },
    })
}

/// `at` as the physics takes it.
const fn coords(at: &Vector3<f64>) -> [f32; 3] {
    [at.x as f32, at.y as f32, at.z as f32]
}

/// `findNearby`: whether the two magnets lie within a section either way of
/// each other.
fn within_reach(first: &Found, second: &Found) -> bool {
    let apart = first.at.sub(&second.at);
    [apart.x, apart.y, apart.z]
        .iter()
        .all(|distance| distance.abs() < REACH)
}
