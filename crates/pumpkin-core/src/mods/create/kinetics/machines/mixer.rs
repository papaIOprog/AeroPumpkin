//! Create's mechanical mixer (`create:mechanical_mixer`), ported from Create
//! 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.mixer`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use super::super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use super::basin;
use super::{BasinMachine, BasinOperating, BasinOperator};
use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, PathComputationType, PlacedArgs, UseWithItemArgs,
};
use crate::mods::create::wrench;
use crate::world::World;

pub const MECHANICAL_MIXER: &str = "create:mechanical_mixer";

/// `CStress.setImpact(4.0)` on `AllBlocks.MECHANICAL_MIXER`.
const STRESS_IMPACT: f32 = 4.0;
/// `SpeedLevel.MEDIUM.getSpeedValue`: the slowest a mixer runs recipes at.
pub(super) const MINIMUM_SPEED: f32 = 30.0;
/// `runningTicks` when the mixer head is down in the basin and mixing.
const MIXING_TICK: i32 = 20;
/// `runningTicks` when the head is back up and the cycle ends.
const CYCLE_END: i32 = 40;

#[derive(Default)]
struct Mixing {
    running: bool,
    running_ticks: i32,
    processing_ticks: i32,
}

/// Create's `MechanicalMixerBlockEntity`.
pub struct MixerBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    mixing: Mutex<Mixing>,
    operating: BasinOperating,
    changed: AtomicBool,
}

impl MixerBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            mixing: Mutex::new(Mixing::default()),
            operating: BasinOperating::default(),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let mixer = Self::new(position);
        *mixer
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut mixing = mixer
            .mixing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mixing.running = nbt.get_bool("Running").unwrap_or(false);
        mixing.running_ticks = nbt.get_int("Ticks").unwrap_or(0);
        drop(mixing);
        mixer.operating.read_nbt(nbt);
        mixer
    }

    fn speed(&self) -> f32 {
        kinetics::cell_speed(&self.kinetic)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `startProcessingBasin`: starts a new cycle unless the head is already
    /// going down or mixing.
    fn start_processing_basin(&self) {
        let mut mixing = self
            .mixing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if mixing.running && mixing.running_ticks <= MIXING_TICK {
            return;
        }
        mixing.running = true;
        mixing.running_ticks = 0;
        drop(mixing);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `onBasinRemoved`.
    fn on_basin_removed(&self) {
        let mut mixing = self
            .mixing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !mixing.running {
            return;
        }
        mixing.running_ticks = CYCLE_END;
        mixing.running = false;
    }

    /// `MechanicalMixerBlockEntity.tick`.
    fn tick_mixer(&self, world: &Arc<World>) {
        let speed = self.speed().abs();
        let finished = {
            let mut mixing = self
                .mixing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if mixing.running_ticks >= CYCLE_END {
                mixing.running = false;
                mixing.running_ticks = 0;
                true
            } else {
                false
            }
        };
        if finished {
            self.operating.schedule_update();
            return;
        }

        let mut apply_now = false;
        let mut mixing = self
            .mixing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !mixing.running {
            return;
        }
        if speed < MINIMUM_SPEED {
            if mixing.running_ticks < MIXING_TICK {
                mixing.running_ticks = CYCLE_END - mixing.running_ticks;
            } else if mixing.running_ticks == MIXING_TICK {
                mixing.running_ticks += 1;
            }
        }
        if mixing.running_ticks == MIXING_TICK {
            if mixing.processing_ticks < 0 {
                mixing.processing_ticks = processing_ticks(speed, self.operating.recipe_duration());
            } else {
                mixing.processing_ticks -= 1;
                if mixing.processing_ticks == 0 {
                    mixing.running_ticks += 1;
                    mixing.processing_ticks = -1;
                    apply_now = true;
                }
            }
        }
        if mixing.running_ticks != MIXING_TICK {
            mixing.running_ticks += 1;
        }
        drop(mixing);

        if apply_now {
            self.operating.apply_basin_recipe(world, self.position, || {
                // `continueWithPreviousRecipe`: stay down in the basin for
                // the next batch instead of rising and coming back down.
                self.mixing
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .running_ticks = MIXING_TICK;
            });
            self.changed.store(true, Ordering::Relaxed);
        }
    }
}

/// `MechanicalMixerBlockEntity.tick`'s `processingTicks` formula:
/// `max(log2((int)(512 / speed)) * ceil(recipeSpeed * 15) + 1, 1)`.
fn processing_ticks(speed: f32, duration: u32) -> i32 {
    let recipe_speed = if duration == 0 {
        1.0f32
    } else {
        duration as f32 / 100.0
    };
    // Java casts the float to an int first, so a stopped mixer saturates.
    let ratio = (512.0 / speed) as i32;
    let log = if ratio <= 0 { 0 } else { ratio.ilog2() as i32 };
    (log * (recipe_speed * 15.0).ceil() as i32 + 1).max(1)
}

impl KineticEntity for MixerBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        STRESS_IMPACT
    }

    fn speed_changed(&self, _world: &Arc<World>, _previous: f32) {
        self.operating
            .speed_changed(kinetics::cell_speed(&self.kinetic));
    }
}

impl BasinOperator for MixerBlockEntity {
    fn schedule_basin_update(&self) {
        self.operating.schedule_update();
    }

    fn basin_removed(&self) {
        self.operating.mark_removed();
    }
}

impl BlockEntity for MixerBlockEntity {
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
        if self.operating.take_removed() {
            self.on_basin_removed();
            self.sync(world);
            return;
        }
        let running = self
            .mixing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .running;
        self.operating.update_basin(
            world,
            self.position,
            BasinMachine::Mixer,
            self.speed(),
            running,
            |_recipe| self.start_processing_basin(),
        );
        self.tick_mixer(world);
        if self.changed.swap(false, Ordering::Relaxed) {
            self.sync(world);
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let kinetic = *self
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kinetics::write_nbt(&kinetic, nbt);
        let mixing = self
            .mixing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Running", mixing.running);
        nbt.put_int("Ticks", mixing.running_ticks);
        drop(mixing);
        self.operating.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        MECHANICAL_MIXER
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

    fn basin_operator(&self) -> Option<&dyn BasinOperator> {
        Some(self)
    }
}

/// Create's `MechanicalMixerBlock`: driven through its small cogwheel, it
/// mixes recipes in the basin two blocks below at 30 RPM or faster.
pub struct MixerBlock;

impl BlockMetadata for MixerBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[MECHANICAL_MIXER])
    }
}

impl BlockBehaviour for MixerBlock {
    /// `canSurvive`: never right on a basin.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.world
            .is_none_or(|world| !basin::is_basin(world, &args.position.down()))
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

    fn is_pathfindable(
        &self,
        _state: &pumpkin_data::BlockState,
        _kind: PathComputationType,
    ) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::processing_ticks;

    #[test]
    fn a_mixer_takes_fewer_ticks_at_higher_speed() {
        // 32 RPM: log2(16) * 15 + 1 = 61; 256 RPM: log2(2) * 15 + 1 = 16.
        assert_eq!(processing_ticks(32.0, 0), 61);
        assert_eq!(processing_ticks(256.0, 0), 16);
        assert_eq!(processing_ticks(64.0, 200), 91);
    }
}
