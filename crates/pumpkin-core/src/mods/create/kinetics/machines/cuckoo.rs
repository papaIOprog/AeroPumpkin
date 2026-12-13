//! Create's cuckoo clock (`create:cuckoo_clock` and
//! `create:mysterious_cuckoo_clock`), ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.clock`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use pumpkin_data::dimension::Dimension;
use pumpkin_data::{Block, BlockState, BlockStateId, HorizontalFacingExt};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, OnPlaceArgs, PathComputationType, PlacedArgs, UseWithItemArgs,
};
use crate::entity::EntityBase;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, with};
use crate::world::{ExplosionInteraction, World};

pub const CUCKOO_CLOCK: &str = "create:cuckoo_clock";
pub const MYSTERIOUS_CUCKOO_CLOCK: &str = "create:mysterious_cuckoo_clock";

/// `CStress.setImpact(1)` in `BuilderTransformers.cuckooClock`.
const STRESS_IMPACT: f32 = 1.0;

/// `CuckooClockBlockEntity.Animation`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Animation {
    Pig,
    Creeper,
    Surprise,
    #[default]
    None,
}

impl Animation {
    const fn nbt_name(self) -> &'static str {
        match self {
            Self::Pig => "PIG",
            Self::Creeper => "CREEPER",
            Self::Surprise => "SURPRISE",
            Self::None => "NONE",
        }
    }
}

#[derive(Default)]
struct ClockState {
    animation: Animation,
    progress: i32,
    send_animation: bool,
}

/// Create's `CuckooClockBlockEntity`.
pub struct CuckooClockBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    state: Mutex<ClockState>,
}

impl CuckooClockBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            state: Mutex::new(ClockState::default()),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let clock = Self::new(position);
        *clock
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        clock
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `startAnimation`.
    fn start_animation(&self, world: &Arc<World>, kind: Animation) {
        let mysterious = world.get_block(&self.position).name == MYSTERIOUS_CUCKOO_CLOCK;
        let actual = if mysterious {
            Animation::Surprise
        } else {
            kind
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.animation = actual;
        state.progress = 0;
        state.send_animation = true;
        drop(state);
        self.sync(world);
    }
}

/// Converts a world's `time_of_day` into `(hours, minutes)` as
/// `CuckooClockBlockEntity.tick` reads it.
#[must_use]
const fn clock_time(time_of_day: i64) -> (i64, i64) {
    let day_time = time_of_day.rem_euclid(24_000);
    let hours = (day_time / 1000 + 6) % 24;
    let minutes = (day_time % 1000) * 60 / 1000;
    (hours, minutes)
}

impl KineticEntity for CuckooClockBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }
}

impl BlockEntity for CuckooClockBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if kinetics::blocks::count_down(
            &mut self
                .kinetic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            false,
        ) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        if kinetics::cell_speed(&self.kinetic) == 0.0 || world.dimension != Dimension::OVERWORLD {
            return;
        }
        let time_of_day = world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .time_of_day;
        let (hours, minutes) = clock_time(time_of_day);

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.animation == Animation::None {
            let trigger = if hours == 12 && minutes < 5 {
                Some(Animation::Pig)
            } else if hours == 18 && minutes > 31 && minutes < 36 {
                Some(Animation::Creeper)
            } else {
                None
            };
            drop(state);
            if let Some(kind) = trigger {
                self.start_animation(world, kind);
            }
            return;
        }
        let prev = state.progress;
        state.progress += 1;
        let explode = state.animation == Animation::Surprise && state.progress == 50;
        if prev > 100 {
            state.animation = Animation::None;
        }
        drop(state);

        if explode {
            world.set_block_state(
                &self.position,
                Block::AIR.default_state.id,
                BlockFlags::NOTIFY_ALL | BlockFlags::SKIP_DROPS,
            );
            world.explode(
                self.position.to_centered_f64(),
                3.0,
                ExplosionInteraction::Block,
            );
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.send_animation {
            nbt.put_string("Animation", state.animation.nbt_name().to_owned());
            state.send_animation = false;
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        CUCKOO_CLOCK
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        let entity: Arc<dyn BlockEntity> = Arc::clone(&self) as Arc<dyn BlockEntity>;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Create's `CuckooClockBlock` (both regular and mysterious).
pub struct CuckooClockBlock;

impl BlockMetadata for CuckooClockBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[CUCKOO_CLOCK, MYSTERIOUS_CUCKOO_CLOCK])
    }
}

impl BlockBehaviour for CuckooClockBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing_dir = kinetics::blocks::preferred_horizontal_facing(args.world, args.position)
            .map_or_else(
                || {
                    args.player
                        .get_entity()
                        .get_horizontal_facing()
                        .to_block_direction()
                        .opposite()
                },
                |dir| dir.opposite(),
            );
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing_dir),
        )
        .unwrap_or(args.block.default_state.id)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        BlockActionResult::PassToDefaultBlockAction
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::clock_time;

    #[test]
    fn clock_time_maps_day_ticks_to_noon_and_sunset() {
        assert_eq!(clock_time(6000), (12, 0));
        assert_eq!(clock_time(12_550), (18, 33));
        assert_eq!(clock_time(0), (6, 0));
    }
}
