//! Create's mechanical press (`create:mechanical_press`) and its
//! `PressingBehaviour`, ported from Create 6.0.10 (MIT).
//!
//! `C:` is `com.simibubi.create.content.kinetics.press`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pumpkin_data::HorizontalFacingExt;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::mods::ProcessingRecipe;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::super::{
    self as kinetics, BeltProcessor, KineticCell, KineticData, KineticEntity, Processing,
    TransportedResult,
};
use super::basin;
use super::{BasinMachine, BasinOperating, BasinOperator};
use crate::block::entities::BlockEntity;
use crate::block::{
    BlockBehaviour, BlockMetadata, CanPlaceAtArgs, OnPlaceArgs, PathComputationType, PlacedArgs,
};
use crate::entity::EntityBase;
use crate::entity::item::ItemEntity;
use crate::mods::create::kinetics::belt::TransportedItemStack;
use crate::mods::create::kinetics::blocks;
use crate::mods::create::kinetics::processing::apply_recipe_on;
use crate::mods::create::logistics::depot::depot_at;
use crate::mods::create::wrench;
use crate::mods::simulated::directional_axis::{direction_name, with};
use crate::world::World;

pub const MECHANICAL_PRESS: &str = "create:mechanical_press";

/// `CStress.setImpact(8.0)` on `AllBlocks.MECHANICAL_PRESS`.
const STRESS_IMPACT: f32 = 8.0;
/// `PressingBehaviour.CYCLE`: the ticks a press takes to come down and go
/// back up.
pub(super) const CYCLE: i32 = 240;
/// `PressingBehaviour.ENTITY_SCAN`: ticks between looking for items on the
/// ground below.
const ENTITY_SCAN: i32 = 10;
/// `CRecipes.bulkPressing` default: one item of a stack at a time.
const BULK_PRESSING: bool = false;

/// `PressingBehaviour.Mode`, in the order its ordinal is saved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    World,
    Belt,
    Basin,
}

impl Mode {
    const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Belt,
            2 => Self::Basin,
            _ => Self::World,
        }
    }
}

/// `PressingBehaviour`'s state.
#[derive(Default)]
struct Pressing {
    running: bool,
    prev_running_ticks: i32,
    running_ticks: i32,
    finished: bool,
    mode: Mode,
    entity_scan_cooldown: i32,
}

/// Create's `MechanicalPressBlockEntity`.
pub struct PressBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    pressing: Mutex<Pressing>,
    operating: BasinOperating,
    changed: AtomicBool,
}

impl PressBlockEntity {
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            pressing: Mutex::new(Pressing::default()),
            operating: BasinOperating::default(),
            changed: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        let press = Self::new(position);
        *press
            .kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kinetics::read_nbt(nbt);
        let mut pressing = press
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pressing.running = nbt.get_bool("Running").unwrap_or(false);
        pressing.mode = Mode::from_index(nbt.get_int("Mode").unwrap_or(0));
        pressing.finished = nbt.get_bool("Finished").unwrap_or(false);
        pressing.running_ticks = nbt.get_int("Ticks").unwrap_or(0);
        pressing.prev_running_ticks = pressing.running_ticks;
        drop(pressing);
        press.operating.read_nbt(nbt);
        press
    }

    fn speed(&self) -> f32 {
        kinetics::cell_speed(&self.kinetic)
    }

    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    /// `getRecipe`: the pressing recipe of `stack`.
    fn belt_recipe(stack: &ItemStack) -> Option<&'static ProcessingRecipe> {
        pumpkin_data::mods::processing_recipe("create:pressing", stack.item)
    }

    /// `PressingBehaviour.start`.
    fn start(&self, mode: Mode) {
        let mut pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pressing.mode = mode;
        pressing.running = true;
        pressing.prev_running_ticks = 0;
        pressing.running_ticks = 0;
        drop(pressing);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `MechanicalPressBlockEntity.startProcessingBasin`: a press that is
    /// still coming down goes on with the new recipe instead of starting over.
    fn start_processing_basin(&self) {
        let busy = {
            let pressing = self
                .pressing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pressing.running && pressing.running_ticks <= CYCLE / 2
        };
        if busy {
            return;
        }
        self.start(Mode::Basin);
    }

    /// `onBasinRemoved`.
    fn on_basin_removed(&self) {
        let mut pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pressing.running = false;
        pressing.running_ticks = 0;
        drop(pressing);
        self.changed.store(true, Ordering::Relaxed);
    }

    /// `getRunningTickSpeed`: `lerp(|speed| / 512, 1, 60)` as an int, or 0
    /// when stopped.
    fn running_tick_speed(&self) -> i32 {
        let speed = self.speed();
        if speed == 0.0 {
            return 0;
        }
        (1.0 + (speed.abs() / 512.0).clamp(0.0, 1.0) * 59.0) as i32
    }

    /// `PressingBehaviour.tick`, the server's half.
    fn tick_pressing(&self, world: &Arc<World>) {
        let speed = self.speed();
        let (running, running_ticks, mode) = {
            let pressing = self
                .pressing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (pressing.running, pressing.running_ticks, pressing.mode)
        };
        if !running {
            self.scan_for_items(world, speed);
            return;
        }
        // The press lands halfway down.
        if running_ticks == CYCLE / 2 && speed != 0.0 {
            match mode {
                Mode::World => self.apply_in_world(world),
                Mode::Basin => {
                    if self
                        .operating
                        .apply_basin_recipe(world, self.position, || {})
                    {
                        self.changed.store(true, Ordering::Relaxed);
                    }
                }
                Mode::Belt => {}
            }
            self.play_activation(world, speed);
            self.changed.store(true, Ordering::Relaxed);
        }
        if running_ticks > CYCLE {
            let mut pressing = self
                .pressing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pressing.finished = true;
            pressing.running = false;
            drop(pressing);
            self.on_pressing_completed(world);
            self.changed.store(true, Ordering::Relaxed);
            return;
        }
        let step = self.running_tick_speed();
        let mut pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pressing.prev_running_ticks = pressing.running_ticks;
        pressing.running_ticks += step;
        if pressing.prev_running_ticks < CYCLE / 2 && pressing.running_ticks >= CYCLE / 2 {
            pressing.running_ticks = CYCLE / 2;
        }
    }

    /// The first half of the idle `tick`: every `ENTITY_SCAN` ticks an item
    /// with a recipe on the ground below starts a press, unless a belt, a
    /// depot or a basin is below, which the press hears of another way.
    fn scan_for_items(&self, world: &Arc<World>, speed: f32) {
        if speed == 0.0 {
            return;
        }
        let mut pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pressing.entity_scan_cooldown > 0 {
            pressing.entity_scan_cooldown -= 1;
        }
        if pressing.entity_scan_cooldown > 0 {
            return;
        }
        pressing.entity_scan_cooldown = ENTITY_SCAN;
        drop(pressing);
        let below = self.position.down();
        let handler_below = below.down();
        if kinetics::belt::belt_at(world, &handler_below).is_some()
            || depot_at(world, &handler_below).is_some()
        {
            return;
        }
        if basin::is_basin(world, &handler_below) {
            return;
        }
        let low = below.0.to_f64().add_raw(0.125, 0.125, 0.125);
        let high = below.0.to_f64().add_raw(0.875, 0.875, 0.875);
        for entity in world.get_entities_at_box(&BoundingBox::new(low, high)) {
            let Some(item) = entity.get_item_entity() else {
                continue;
            };
            if item.get_entity().is_removed()
                || !item.get_entity().on_ground.load(Ordering::Relaxed)
            {
                continue;
            }
            let stack = item
                .get_item_stack()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if Self::belt_recipe(&stack).is_some() {
                self.start(Mode::World);
                return;
            }
        }
    }

    /// `applyInWorld`: every item with a recipe on the ground below is
    /// pressed, one when not in bulk.
    fn apply_in_world(&self, world: &Arc<World>) {
        let below = self.position.down();
        let low = below.0.to_f64();
        let high = low.add_raw(1.0, 1.0, 1.0);
        for entity in world.get_entities_at_box(&BoundingBox::new(low, high)) {
            let Some(item) = entity.get_item_entity() else {
                continue;
            };
            if item.get_entity().is_removed()
                || !item.get_entity().on_ground.load(Ordering::Relaxed)
            {
                continue;
            }
            self.pressing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entity_scan_cooldown = 0;
            if try_process_in_world(world, item) {
                self.changed.store(true, Ordering::Relaxed);
            }
            if !BULK_PRESSING {
                break;
            }
        }
    }

    /// `onPressingCompleted`: a basin that still matches the recipe is
    /// pressed again; any other is looked at.
    fn on_pressing_completed(&self, world: &Arc<World>) {
        let on_basin = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mode
            == Mode::Basin;
        let basin = basin::basin_at(world, &self.position.down().down());
        if on_basin
            && basin
                .as_ref()
                .is_some_and(|basin| basin.can_continue_processing())
            && self.operating.matches_basin_recipe(world, self.position)
        {
            self.start_processing_basin();
        } else {
            self.operating.schedule_update();
        }
    }

    /// `AllSoundEvents.MECHANICAL_PRESS_ACTIVATION` at the press.
    fn play_activation(&self, world: &Arc<World>, speed: f32) {
        let at = self.position.to_centered_f64();
        let pitch = 0.75 + speed.abs() / 1024.0;
        world.play_sound_fine(
            Sound::BlockAnvilLand,
            SoundCategory::Blocks,
            &at,
            0.125 * 0.5,
            pitch,
        );
        world.play_sound_fine(
            Sound::EntityItemBreak,
            SoundCategory::Blocks,
            &at,
            0.5 * 0.5,
            pitch,
        );
    }
}

/// `tryProcessInWorld`: the item entity's stack takes its recipe: all of it
/// when it may be processed in bulk or holds one item, one item of it
/// otherwise, the results thrown beside it. Whether it had a recipe.
fn try_process_in_world(world: &Arc<World>, item: &ItemEntity) -> bool {
    let stack = item
        .get_item_stack()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(recipe) = PressBlockEntity::belt_recipe(&stack) else {
        return false;
    };
    let position = item.get_entity().pos.load();
    let velocity = item.get_entity().velocity.load();
    if BULK_PRESSING || stack.item_count == 1 {
        // `RecipeApplier.applyRecipeOn(ItemEntity, ...)`: the first result
        // takes the entity's place, the others fly on with it.
        let mut outputs = apply_recipe_on(&stack, recipe);
        if outputs.is_empty() {
            item.get_entity().remove();
            return true;
        }
        let first = outputs.remove(0);
        *item
            .get_item_stack()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = first;
        for stack in outputs {
            world.drop_stack_at(position, velocity, stack);
        }
        return true;
    }
    let one = stack.copy_with_count(1);
    for stack in apply_recipe_on(&one, recipe) {
        world.drop_stack_at(position, offset_randomly(Vector3::default(), 0.05), stack);
    }
    let mut held = item
        .get_item_stack()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    held.decrement(1);
    true
}

/// `VecHelper.offsetRandomly`.
fn offset_randomly(vector: Vector3<f64>, radius: f64) -> Vector3<f64> {
    let radius = radius * 2.0;
    Vector3::new(
        vector.x + (rand::random::<f64>() - 0.5) * radius,
        vector.y + (rand::random::<f64>() - 0.5) * radius,
        vector.z + (rand::random::<f64>() - 0.5) * radius,
    )
}

impl KineticEntity for PressBlockEntity {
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

impl BasinOperator for PressBlockEntity {
    fn schedule_basin_update(&self) {
        self.operating.schedule_update();
    }

    fn basin_removed(&self) {
        self.operating.mark_removed();
    }
}

/// `BeltPressingCallbacks`.
impl BeltProcessor for PressBlockEntity {
    /// `onItemReceived`: a running press holds what comes; a stopped one
    /// passes it; an idle one with a recipe for it starts a cycle.
    fn received(
        &self,
        _world: &Arc<World>,
        item: &mut TransportedItemStack,
        _space: &BlockPos,
    ) -> (Processing, TransportedResult) {
        if self.speed() == 0.0 {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        let pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pressing.running {
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        if Self::belt_recipe(&item.stack).is_none() {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        drop(pressing);
        self.start(Mode::Belt);
        (Processing::Hold, TransportedResult::DoNothing)
    }

    /// `whenItemHeld`: at the middle of its cycle the held stack takes its
    /// recipe, all of it or one item, and stays held.
    fn held(
        &self,
        _world: &Arc<World>,
        item: &mut TransportedItemStack,
        _space: &BlockPos,
    ) -> (Processing, TransportedResult) {
        if self.speed() == 0.0 {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        let pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !pressing.running {
            return (Processing::Pass, TransportedResult::DoNothing);
        }
        if pressing.running_ticks != CYCLE / 2 {
            return (Processing::Hold, TransportedResult::DoNothing);
        }
        let Some(recipe) = Self::belt_recipe(&item.stack) else {
            return (Processing::Pass, TransportedResult::DoNothing);
        };
        let whole = BULK_PRESSING || item.stack.item_count == 1;
        let pressed = if BULK_PRESSING {
            item.stack.clone()
        } else {
            item.stack.copy_with_count(1)
        };
        let outputs: Vec<TransportedItemStack> = apply_recipe_on(&pressed, recipe)
            .into_iter()
            .map(|stack| item.similar(stack))
            .collect();
        item.clear_fan_processing();
        let result = if whole {
            if outputs.is_empty() {
                TransportedResult::Remove
            } else {
                TransportedResult::Convert {
                    outputs,
                    held: None,
                }
            }
        } else {
            let mut left = item.clone();
            left.stack.decrement(1);
            TransportedResult::Convert {
                outputs,
                held: Some(left),
            }
        };
        drop(pressing);
        self.changed.store(true, Ordering::Relaxed);
        (Processing::Hold, result)
    }
}

impl BlockEntity for PressBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        if blocks::count_down(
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
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .running;
        self.operating.update_basin(
            world,
            self.position,
            BasinMachine::Press,
            self.speed(),
            running,
            |_recipe| self.start_processing_basin(),
        );
        self.tick_pressing(world);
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
        let pressing = self
            .pressing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        nbt.put_bool("Running", pressing.running);
        nbt.put_int("Mode", pressing.mode as i32);
        nbt.put_bool("Finished", pressing.finished);
        nbt.put_int("Ticks", pressing.running_ticks);
        drop(pressing);
        self.operating.write_nbt(nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        MECHANICAL_PRESS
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

    fn belt_processor(&self) -> Option<&dyn BeltProcessor> {
        Some(self)
    }

    fn basin_operator(&self) -> Option<&dyn BasinOperator> {
        Some(self)
    }
}

/// Create's `MechanicalPressBlock`: turned along the way it faces, it
/// presses items on the ground, on a belt or in a basin below.
pub struct PressBlock;

impl BlockMetadata for PressBlock {
    fn ids() -> Box<[pumpkin_data::BlockId]> {
        crate::mods::ported_blocks("create", &[MECHANICAL_PRESS])
    }
}

impl BlockBehaviour for PressBlock {
    /// `getStateForPlacement`: facing the horizontal shaft beside it, else
    /// away from the player.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> pumpkin_data::BlockStateId {
        let facing_dir = blocks::preferred_horizontal_facing(args.world, args.position)
            .unwrap_or_else(|| {
                args.player
                    .get_entity()
                    .get_horizontal_facing()
                    .to_block_direction()
                    .opposite()
            });
        with(
            args.block,
            args.block.default_state.id,
            "facing",
            direction_name(facing_dir),
        )
        .unwrap_or(args.block.default_state.id)
    }

    /// `canSurvive`: never right on a basin.
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        args.world
            .is_none_or(|world| !basin::is_basin(world, &args.position.down()))
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(
        &self,
        args: crate::block::UseWithItemArgs<'_>,
    ) -> crate::block::registry::BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        crate::block::registry::BlockActionResult::PassToDefaultBlockAction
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
    use super::{CYCLE, offset_randomly};
    use pumpkin_util::math::vector3::Vector3;

    #[test]
    fn a_press_lands_halfway_through_its_cycle() {
        assert_eq!(CYCLE / 2, 120);
    }

    #[test]
    fn an_offset_stays_within_its_radius() {
        for _ in 0..64 {
            let offset = offset_randomly(Vector3::default(), 0.05);
            assert!(offset.x.abs() <= 0.05 && offset.y.abs() <= 0.05 && offset.z.abs() <= 0.05);
        }
    }
}
