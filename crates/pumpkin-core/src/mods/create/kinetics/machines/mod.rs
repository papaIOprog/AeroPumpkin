//! Create's kinetic machines: the millstone, the basin with the blaze burner
//! under it, and the press and the mixer that run recipes on what a basin
//! holds. Ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics` and
//! `com.simibubi.create.content.processing`.

pub mod basin;
pub mod burner;
pub mod crafter;
pub mod cuckoo;
pub mod deployer;
pub mod fan;
pub mod millstone;
pub mod mixer;
pub mod press;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

use self::basin::{BASIN, BasinBlockEntity, OperatingRecipe};
use crate::block::entities::BlockEntity;
use crate::world::World;

/// `BasinOperatingBlockEntity`: a machine two above a basin that runs
/// recipes on what it holds.
pub trait BasinOperator: Send + Sync {
    /// `basinChecker.scheduleUpdate()`.
    fn schedule_basin_update(&self);
    /// `basinRemoved = true`.
    fn basin_removed(&self);
}

/// Which recipes a machine above a basin runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BasinMachine {
    Press,
    Mixer,
}

impl BasinMachine {
    /// `IRotate.getMinimumRequiredSpeedLevel`: the mixer needs `SpeedLevel.MEDIUM`.
    const fn minimum_speed(self) -> f32 {
        match self {
            Self::Press => 0.0,
            Self::Mixer => mixer::MINIMUM_SPEED,
        }
    }
}

/// What `BasinOperatingBlockEntity` keeps besides its kinetics.
struct BasinOperating {
    /// `currentRecipe`.
    recipe: Mutex<Option<OperatingRecipe>>,
    /// `basinChecker`'s `NeedsUpdate`.
    update_pending: AtomicBool,
    /// `basinRemoved`.
    removed: AtomicBool,
}

impl Default for BasinOperating {
    fn default() -> Self {
        Self {
            recipe: Mutex::new(None),
            update_pending: AtomicBool::new(false),
            removed: AtomicBool::new(false),
        }
    }
}

impl BasinOperating {
    /// `BasinOperatingBlockEntity.onSpeedChanged`: a machine that stopped
    /// takes its basin as removed, and either way looks at it again.
    pub(super) fn speed_changed(&self, speed: f32) {
        if speed == 0.0 {
            self.removed.store(true, Ordering::Relaxed);
        }
        self.schedule_update();
    }

    /// `basinChecker.scheduleUpdate`.
    pub(super) fn schedule_update(&self) {
        self.update_pending.store(true, Ordering::Relaxed);
    }

    /// `basinRemoved = true`, as a basin tells its operator it is gone.
    pub(super) fn mark_removed(&self) {
        self.removed.store(true, Ordering::Relaxed);
    }

    /// `BasinOperatingBlockEntity.tick`: whether the basin was removed since
    /// the last tick, when `onBasinRemoved` is due and nothing else ticks.
    pub(super) fn take_removed(&self) -> bool {
        self.removed.swap(false, Ordering::Relaxed)
    }

    /// `DeferralBehaviour.tick` with `updateBasin`: a scheduled check looks
    /// for a recipe the basin can run and starts the first with `start`.
    fn update_basin(
        &self,
        world: &Arc<World>,
        position: BlockPos,
        machine: BasinMachine,
        speed: f32,
        running: bool,
        start: impl FnOnce(&OperatingRecipe),
    ) {
        if !self.update_pending.swap(false, Ordering::Relaxed) {
            return;
        }
        // A speed requirement, a stopped machine and a running one end the
        // search; so does a basin with nothing to run or nowhere to put it.
        if speed.abs() < machine.minimum_speed() || running {
            return;
        }
        let Some(basin) = Self::basin(world, position) else {
            return;
        };
        if !basin.can_continue_processing() {
            return;
        }
        let Some(recipe) = basin::matching_recipes(world, &basin, machine)
            .into_iter()
            .next()
        else {
            return;
        };
        *self
            .recipe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(recipe.clone());
        start(&recipe);
    }

    /// `applyBasinRecipe`: runs `currentRecipe` on the basin; whether it did.
    /// A basin that was waiting for nothing and still matches the recipe
    /// goes on with it through `continue_with_previous`.
    pub(super) fn apply_basin_recipe(
        &self,
        world: &Arc<World>,
        position: BlockPos,
        continue_with_previous: impl FnOnce(),
    ) -> bool {
        let recipe = self
            .recipe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(recipe) = recipe else {
            return false;
        };
        let Some(basin) = Self::basin(world, position) else {
            return false;
        };
        let was_empty = basin.can_continue_processing();
        if !basin.apply(world, &recipe, false) {
            return false;
        }
        if was_empty && basin.matches(world, &recipe) {
            continue_with_previous();
        }
        basin.contents_changed();
        true
    }

    /// `matchBasinRecipe`: whether the current recipe still runs on the basin.
    pub(super) fn matches_basin_recipe(&self, world: &Arc<World>, position: BlockPos) -> bool {
        let recipe = self
            .recipe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        recipe.is_some_and(|recipe| {
            Self::basin(world, position).is_some_and(|basin| basin.matches(world, &recipe))
        })
    }

    /// The current recipe's `getProcessingDuration`; 0 of none.
    pub(super) fn recipe_duration(&self) -> u32 {
        self.recipe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or(0, OperatingRecipe::duration)
    }

    /// `getBasin`: the basin two below.
    fn basin(world: &World, position: BlockPos) -> Option<Arc<BasinBlockEntity>> {
        basin::basin_at(world, &position.down().down())
    }

    /// The `DeferralBehaviour`'s `write`: `NeedsUpdate`.
    pub(super) fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_bool("NeedsUpdate", self.update_pending.load(Ordering::Relaxed));
    }

    /// Its `read`.
    pub(super) fn read_nbt(&self, nbt: &NbtCompound) {
        self.update_pending.store(
            nbt.get_bool("NeedsUpdate").unwrap_or(false),
            Ordering::Relaxed,
        );
    }
}

/// The block entity of the machine type `kind` whose logic Pumpkin runs, as
/// a new one at `position`; `None` for any other type.
#[must_use]
pub fn create_block_entity(kind: &str, position: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    Some(match kind {
        millstone::MILLSTONE => Arc::new(millstone::MillstoneBlockEntity::new(position)),
        BASIN => Arc::new(basin::BasinBlockEntity::new(position)),
        burner::HEATER => Arc::new(burner::BlazeBurnerBlockEntity::new(position)),
        press::MECHANICAL_PRESS => Arc::new(press::PressBlockEntity::new(position)),
        mixer::MECHANICAL_MIXER => Arc::new(mixer::MixerBlockEntity::new(position)),
        fan::ENCASED_FAN => Arc::new(fan::EncasedFanBlockEntity::new(position)),
        fan::NOZZLE => Arc::new(fan::NozzleBlockEntity::new(position)),
        deployer::DEPLOYER => Arc::new(deployer::DeployerBlockEntity::new(position)),
        crafter::MECHANICAL_CRAFTER => Arc::new(crafter::CrafterBlockEntity::new(position)),
        cuckoo::CUCKOO_CLOCK => Arc::new(cuckoo::CuckooClockBlockEntity::new(position)),
        _ => return None,
    })
}

/// The same from the NBT a chunk or a move kept of it.
#[must_use]
pub fn block_entity_from_nbt(
    kind: &str,
    nbt: &NbtCompound,
    position: BlockPos,
) -> Option<Arc<dyn BlockEntity>> {
    Some(match kind {
        millstone::MILLSTONE => Arc::new(millstone::MillstoneBlockEntity::read(nbt, position)),
        BASIN => Arc::new(basin::BasinBlockEntity::read(nbt, position)),
        burner::HEATER => Arc::new(burner::BlazeBurnerBlockEntity::read(nbt, position)),
        press::MECHANICAL_PRESS => Arc::new(press::PressBlockEntity::read(nbt, position)),
        mixer::MECHANICAL_MIXER => Arc::new(mixer::MixerBlockEntity::read(nbt, position)),
        fan::ENCASED_FAN => Arc::new(fan::EncasedFanBlockEntity::read(nbt, position)),
        fan::NOZZLE => Arc::new(fan::NozzleBlockEntity::read(nbt, position)),
        deployer::DEPLOYER => Arc::new(deployer::DeployerBlockEntity::read(nbt, position)),
        crafter::MECHANICAL_CRAFTER => Arc::new(crafter::CrafterBlockEntity::read(nbt, position)),
        cuckoo::CUCKOO_CLOCK => Arc::new(cuckoo::CuckooClockBlockEntity::read(nbt, position)),
        _ => return None,
    })
}
