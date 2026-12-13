//! `BlockBreakingKineticBlockEntity`: a kinetic block that, while it
//! turns, breaks the block in front of it.
//!
//! The drill and the saw are one; what each adds is in [`drill`] and
//! [`saw`]. `C:` is `com.simibubi.create.content.kinetics.base`.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::damage::DamageType;
use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, mods};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;

use super::blocks::count_down;
use super::saw::SawState;
use super::{self as kinetics, KineticCell, KineticData, KineticEntity};
use crate::block::OnEntityCollisionArgs;
use crate::block::block_drops;
use crate::block::entities::BlockEntity;
use crate::mods::simulated::directional_axis::facing;
use crate::world::World;
use crate::world::loot::LootContextParameters;

/// The block entity type of the drill, as the clients name it.
pub const DRILL: &str = "create:drill";
/// The saw's.
pub const SAW: &str = "create:saw";

/// `CStress.setImpact` on the drill and on the saw.
const IMPACT: f32 = 4.0;

/// `DrillBlock.getDamage`, and the saw's: by the speed, from 1 to 10.
#[must_use]
pub fn damage(speed: f32) -> f32 {
    let speed = speed.abs();
    let damage = (speed / 16.0).min(2.0) + (speed / 32.0).min(4.0) + (speed / 64.0).min(4.0);
    damage.clamp(1.0, 10.0)
}

/// `NEXT_BREAKER_ID`: the block breaking animations are told apart by it.
static NEXT_BREAKER_ID: AtomicI32 = AtomicI32::new(0);

/// Allocates a fresh negative block-breaking animation id.
pub(crate) fn next_breaker_id() -> i32 {
    -NEXT_BREAKER_ID.fetch_add(1, Ordering::Relaxed) - 1
}

/// What the block remembers of the one it is breaking.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Breaking {
    /// `ticksUntilNextProgress`: the ticks until the next hit; -1 waits for
    /// the next lazy tick.
    ticks_until_next_progress: i32,
    /// `destroyProgress`, of 10.
    destroy_progress: i32,
    /// `breakerId`: negative, so no miner's animation is taken for it.
    breaker_id: i32,
    target: Option<BlockPos>,
    /// `SmartBlockEntity.lazyTickCounter`: drills resume from `NextTick == -1`
    /// every 10 ticks.
    lazy_tick: i32,
}

impl Default for Breaking {
    fn default() -> Self {
        Self {
            ticks_until_next_progress: 0,
            destroy_progress: 0,
            breaker_id: -NEXT_BREAKER_ID.fetch_add(1, Ordering::Relaxed) - 1,
            target: None,
            lazy_tick: 9,
        }
    }
}

/// Which block-breaking block this is: the drill, or the saw with what it
/// is cutting.
pub enum Tool {
    Drill,
    Saw(Box<SawState>),
}

/// The drill's or the saw's block entity: Create's
/// `BlockBreakingKineticBlockEntity`.
pub struct BreakingBlockEntity {
    position: BlockPos,
    tool: Tool,
    kinetic: KineticCell,
    breaking: Mutex<Breaking>,
}

impl BreakingBlockEntity {
    #[must_use]
    pub fn new(tool: Tool, position: BlockPos) -> Self {
        Self {
            position,
            tool,
            kinetic: Mutex::new(KineticData::default()),
            breaking: Mutex::new(Breaking::default()),
        }
    }

    pub(crate) fn read(tool: Tool, nbt: &NbtCompound, position: BlockPos) -> Self {
        let entity = Self::new(tool, position);
        let mut breaking = entity.lock_breaking();
        breaking.destroy_progress = nbt.get_int("Progress").unwrap_or(0);
        breaking.ticks_until_next_progress = nbt.get_int("NextTick").unwrap_or(0);
        breaking.target =
            crate::mods::create::logistics::inventory::read_block_pos(nbt, "Breaking");
        drop(breaking);
        if let Tool::Saw(saw) = &entity.tool {
            saw.read(nbt);
        }
        *entity.lock_kinetic() = kinetics::read_nbt(nbt);
        entity
    }

    /// The saw's cutting, for a saw.
    pub(crate) fn tool(&self) -> Option<&Tool> {
        matches!(self.tool, Tool::Saw(_)).then_some(&self.tool)
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_breaking(&self) -> MutexGuard<'_, Breaking> {
        self.breaking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getSpeed`: 0 while over-stressed.
    pub(crate) fn speed(&self) -> f32 {
        let data = self.lock_kinetic();
        if data.over_stressed { 0.0 } else { data.speed }
    }

    /// `SawBlockEntity.canProcess`: an upright saw works items.
    pub(crate) fn can_process(&self, world: &World) -> bool {
        self.facing(world) == Some(BlockDirection::Up)
    }

    pub(crate) const fn position(&self) -> BlockPos {
        self.position
    }

    /// `getBlockState().getValue(FACING)`.
    pub(crate) fn facing(&self, world: &World) -> Option<BlockDirection> {
        facing(world.get_block_state_id(&self.position))
    }

    /// `destroyNextTick`.
    pub(crate) fn destroy_next_tick(&self) {
        self.lock_breaking().ticks_until_next_progress = 1;
    }

    /// `shouldRun`: a saw breaks blocks only on a wall.
    fn should_run(&self, world: &World) -> bool {
        match self.tool {
            Tool::Drill => true,
            Tool::Saw(_) => self.facing(world).is_some_and(|f| f.is_horizontal()),
        }
    }

    /// `canBreak`.
    fn can_break(&self, block: &Block, state: &BlockState) -> bool {
        is_breakable(block, state)
            && (matches!(self.tool, Tool::Drill) || super::saw::is_sawable(block, state))
    }

    /// `BlockBreakingKineticBlockEntity.tick`, the part after the kinetic
    /// one: the block in front loses a tenth of its strength per hit.
    fn break_ahead(&self, world: &Arc<World>, speed: f32) {
        let Some(facing) = self.facing(world) else {
            return;
        };
        let breaking_pos = self.position.offset(facing.to_offset());
        let due = {
            let mut breaking = self.lock_breaking();
            breaking.target = Some(breaking_pos);
            if breaking.ticks_until_next_progress < 0 {
                return;
            }
            let due = breaking.ticks_until_next_progress <= 0;
            breaking.ticks_until_next_progress -= 1;
            due
        };
        if !due {
            return;
        }
        let (block, state) = world.get_block_and_state(&breaking_pos);
        let hardness = state.hardness;
        if !self.can_break(block, state) {
            let progress = self.lock_breaking().destroy_progress;
            if progress != 0 {
                self.lock_breaking().destroy_progress = 0;
                self.clear_stage(world, breaking_pos);
            }
            return;
        }
        let break_speed = speed.abs() / 100.0;
        let (progress, breaker_id) = {
            let mut breaking = self.lock_breaking();
            // Java's `(int)` of a division by a hardness of 0 is its
            // largest int, and of an infinity Rust's too.
            let step = (break_speed / hardness) as i32;
            breaking.destroy_progress += step.clamp(1, 10 - breaking.destroy_progress);
            (breaking.destroy_progress, breaking.breaker_id)
        };
        let at = self.position.to_centered_f64();
        world.play_sound_fine(hit_sound(block), SoundCategory::Blocks, &at, 0.25, 1.0);
        if progress >= 10 {
            self.on_block_broken(world, state.id, breaking_pos);
            let mut breaking = self.lock_breaking();
            breaking.destroy_progress = 0;
            breaking.ticks_until_next_progress = -1;
            world.set_block_destroy_stage(breaker_id, breaking_pos, -1);
        } else {
            self.lock_breaking().ticks_until_next_progress = (hardness / break_speed) as i32;
            world.set_block_destroy_stage(breaker_id, breaking_pos, progress as i8);
        }
    }

    /// `onBlockBroken`: the block's drops fall where it stood, and a saw
    /// takes the tree it stood in with it.
    fn on_block_broken(&self, world: &Arc<World>, state: BlockStateId, breaking_pos: BlockPos) {
        destroy_block_as(world, breaking_pos, 1.0, &mut |stack| {
            let mut random = rand::rng();
            let center = breaking_pos.to_centered_f64();
            let at = Vector3::new(
                center.x + random.random_range(-0.125..0.125),
                center.y + random.random_range(-0.125..0.125),
                center.z + random.random_range(-0.125..0.125),
            );
            world.drop_stack_at(at, Vector3::new(0.0, 0.0, 0.0), stack);
        });
        if matches!(self.tool, Tool::Saw(_)) {
            super::saw::cut_tree(world, self.position, breaking_pos, state);
        }
    }

    fn clear_stage(&self, world: &Arc<World>, at: BlockPos) {
        world.set_block_destroy_stage(self.lock_breaking().breaker_id, at, -1);
    }

    /// `invalidate`: the animation of the block it was breaking ends.
    fn invalidate(&self, world: &Arc<World>) {
        let breaking = self.lock_breaking();
        if breaking.destroy_progress != 0
            && let Some(at) = breaking.target
        {
            world.set_block_destroy_stage(breaking.breaker_id, at, -1);
        }
    }
}

impl KineticEntity for BreakingBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    fn stress_impact(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        IMPACT
    }

    /// `onSpeedChanged`: a block that was waiting for a lazy tick looks at
    /// the block in front on the next.
    fn speed_changed(&self, _world: &Arc<World>, _previous: f32) {
        let mut breaking = self.lock_breaking();
        if breaking.destroy_progress == -1 {
            breaking.ticks_until_next_progress = 1;
        }
    }
}

impl BlockEntity for BreakingBlockEntity {
    /// `BlockBreakingKineticBlockEntity.tick`, with the kinetic one in it:
    /// a saw looks at the block in front again at once, a drill at the next
    /// lazy tick; an upright saw works the items on it.
    fn tick(&self, world: &Arc<World>) {
        let speed = self.speed();
        let running = self.should_run(world);
        if running {
            let mut breaking = self.lock_breaking();
            let lazy = if matches!(self.tool, Tool::Saw(_)) {
                true
            } else {
                breaking.lazy_tick += 1;
                if breaking.lazy_tick >= 10 {
                    breaking.lazy_tick = 0;
                    true
                } else {
                    false
                }
            };
            if lazy && breaking.ticks_until_next_progress < 0 {
                breaking.ticks_until_next_progress = 1;
            }
            drop(breaking);
        }
        if count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        if running && speed != 0.0 {
            self.break_ahead(world, speed);
        }
        if let Tool::Saw(saw) = &self.tool {
            saw.tick(self, world);
        }
    }

    /// `invalidate` and `destroy`: the animation ends, a saw gives up what
    /// it was cutting, and the block leaves its network.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.invalidate(world);
        if let Tool::Saw(saw) = &self.tool {
            saw.drop_contents(world, self.position);
        }
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(Tool::Drill, nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        match self.tool {
            Tool::Drill => DRILL,
            Tool::Saw(_) => SAW,
        }
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// What the clients are sent: the same, with the stack a saw is to play
    /// its cut for.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write(&mut nbt, true);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl BreakingBlockEntity {
    /// `write`.
    fn write(&self, nbt: &mut NbtCompound, client_packet: bool) {
        {
            let breaking = self.lock_breaking();
            nbt.put_int("Progress", breaking.destroy_progress);
            nbt.put_int("NextTick", breaking.ticks_until_next_progress);
            if let Some(at) = breaking.target {
                crate::mods::create::logistics::inventory::write_block_pos(nbt, "Breaking", at);
            }
        }
        if let Tool::Saw(saw) = &self.tool {
            saw.write_nbt(nbt, client_packet);
        }
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }
}

/// `BlockBreakingKineticBlockEntity.isBreakable`.
pub(crate) fn is_breakable(block: &Block, state: &BlockState) -> bool {
    !state.is_liquid()
        && !state.is_air()
        && state.hardness != -1.0
        && !mods::block_has_tag(block, "create:non_breakable")
}

/// `DrillBlock.entityInside` and `SawBlock.entityInside`: what stands in a
/// turning block's way is hurt by its speed; items are left alone.
pub(crate) fn entity_inside(args: &OnEntityCollisionArgs<'_>) {
    if args.entity.get_item_entity().is_some() {
        return;
    }
    let block = BoundingBox::from_block(args.position).contract_all(0.1);
    if !block.intersects(&args.entity.get_entity().bounding_box.load()) {
        return;
    }
    let Some(entity) = args.world.get_block_entity(args.position) else {
        return;
    };
    let Some(breaking) = entity.as_any().downcast_ref::<BreakingBlockEntity>() else {
        return;
    };
    let speed = breaking.speed();
    if speed != 0.0 {
        args.entity
            .damage(args.entity, damage(speed), DamageType::GENERIC);
    }
}

/// The block's hit sound, which a client only plays for a miner: by the
/// tool that breaks the block, the closest the server knows.
pub(crate) fn hit_sound(block: &Block) -> Sound {
    if block.has_tag(&tag::Block::MINECRAFT_MINEABLE_AXE) {
        Sound::BlockWoodHit
    } else if block.has_tag(&tag::Block::MINECRAFT_MINEABLE_SHOVEL) {
        Sound::BlockGravelHit
    } else if block.has_tag(&tag::Block::MINECRAFT_MINEABLE_HOE) {
        Sound::BlockGrassHit
    } else {
        Sound::BlockStoneHit
    }
}

/// `BlockHelper.destroyBlockAs` by nobody with nothing: the block's
/// particles by `effect_chance`, its drops to `drop` where the game rules
/// let them, and its place left to the fluid it held.
pub(crate) fn destroy_block_as(
    world: &Arc<World>,
    position: BlockPos,
    effect_chance: f32,
    drop: &mut dyn FnMut(ItemStack),
) {
    let (block, state) = world.get_block_and_state(&position);
    let new = if block.is_waterlogged(state.id) {
        Block::WATER.default_state.id
    } else {
        Block::AIR.default_state.id
    };
    if rand::random::<f32>() < effect_chance {
        world.destroyed_block_effect(&position, state.id, new, None);
    }
    if matches!(
        world.get_game_rule(&GameRule::BlockDrops),
        GameRuleValue::Bool(true)
    ) {
        let params = LootContextParameters {
            block_state: Some(state),
            position: Some(position.to_f64()),
            killed_by_player: Some(false),
            ..Default::default()
        };
        for stack in block_drops(world, block, &params) {
            drop(stack);
        }
    }
    world.set_block_state(&position, new, BlockFlags::NOTIFY_ALL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_damage_follows_the_speed_and_stops_at_ten() {
        assert_eq!(damage(0.0), 1.0);
        // 16 RPM: 1 from the first term, half from the second, a quarter
        // from the third.
        assert!((damage(16.0) - 1.75).abs() < 1e-6);
        // 256 RPM: 2 + 4 + 4, more than the cap.
        assert_eq!(damage(256.0), 10.0);
        assert_eq!(damage(-64.0), 5.0);
    }
}
