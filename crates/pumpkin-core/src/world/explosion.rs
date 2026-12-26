use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
};

use pumpkin_data::{
    Block, BlockState, BlockStateId,
    damage::DamageType,
    entity::EntityType,
    fluid::Fluid,
    tag::{Tag, Taggable},
};
use pumpkin_util::math::{
    boundingbox::BoundingBox, position::BlockPos, vector2::Vector2, vector3::Vector3,
};
use pumpkin_world::chunk::ChunkData;
use pumpkin_world::world::BlockAccessor;
use rand::seq::SliceRandom;
use rustc_hash::FxHashSet;

use crate::{
    block::{ExplodeArgs, drop_loot},
    entity::{Entity, EntityBase},
    world::loot::LootContextParameters,
};

use super::{BlockFlags, World};

/// Defines the type of explosion interaction with the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplosionInteraction {
    None,
    Block,
    Mob,
    Tnt,
    Trigger,
}

/// Defines how an explosion interacts with blocks in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockInteraction {
    /// Keeps blocks intact (no block damage, no drops).
    Keep,
    /// Destroys blocks and drops 100% of items without decay.
    Destroy,
    /// Destroys blocks and applies loot decay based on explosion radius.
    DestroyWithDecay,
    /// Triggers block effects without destroying them.
    TriggerBlock,
}

/// Defines how damage and block destruction are calculated for an explosion.
pub trait ExplosionDamageCalculator: Send + Sync {
    /// Returns the block's explosion resistance. If None, the block is treated as air/empty.
    fn get_block_explosion_resistance(
        &self,
        _explosion: &Explosion,
        _world: &World,
        _pos: &BlockPos,
        block: &Block,
        fluid: &pumpkin_data::fluid::FluidState,
    ) -> Option<f32> {
        if block.default_state.is_air() && fluid.is_empty {
            None
        } else {
            Some(fluid.blast_resistance.max(block.blast_resistance))
        }
    }

    /// Returns whether this block should be destroyed / affected by the explosion.
    fn should_block_explode(
        &self,
        _explosion: &Explosion,
        _world: &World,
        _pos: &BlockPos,
        _block: &Block,
        _power: f32,
    ) -> bool {
        true
    }

    /// Returns whether the entity should take damage from the explosion.
    fn should_damage_entity(&self, _explosion: &Explosion, _entity: &dyn EntityBase) -> bool {
        true
    }

    /// Returns knockback multiplier for the given entity (default 1.0).
    fn get_knockback_multiplier(&self, _entity: &dyn EntityBase) -> f32 {
        1.0
    }

    /// Calculates the damage amount to deal to the entity given the exposure.
    fn get_entity_damage_amount(
        &self,
        explosion: &Explosion,
        entity: &dyn EntityBase,
        exposure: f32,
    ) -> f32 {
        let radius = explosion.power as f64 * 2.0;
        let distance = (entity
            .get_entity()
            .pos
            .load()
            .squared_distance_to_vec(&explosion.pos))
        .sqrt()
            / radius;
        let damage_multiplier = (1.0 - distance) * exposure as f64;
        (f64::midpoint(damage_multiplier * damage_multiplier, damage_multiplier)
            * 7.0
            * explosion.power as f64
            + 1.0) as f32
    }
}

/// Default explosion damage calculator implementing vanilla standard explosion rules.
pub struct DefaultExplosionDamageCalculator;

impl ExplosionDamageCalculator for DefaultExplosionDamageCalculator {}

/// A configurable explosion damage calculator (e.g. for wind charges, mace wind bursts).
pub struct SimpleExplosionDamageCalculator {
    pub damages_entities: bool,
    pub damages_blocks: bool,
    pub knockback_multiplier: Option<f32>,
    pub immune_blocks: Option<&'static Tag>,
}

impl SimpleExplosionDamageCalculator {
    #[must_use]
    pub const fn new(
        damages_entities: bool,
        damages_blocks: bool,
        knockback_multiplier: Option<f32>,
        immune_blocks: Option<&'static Tag>,
    ) -> Self {
        Self {
            damages_entities,
            damages_blocks,
            knockback_multiplier,
            immune_blocks,
        }
    }
}

impl ExplosionDamageCalculator for SimpleExplosionDamageCalculator {
    fn get_block_explosion_resistance(
        &self,
        _explosion: &Explosion,
        _world: &World,
        _pos: &BlockPos,
        block: &Block,
        fluid: &pumpkin_data::fluid::FluidState,
    ) -> Option<f32> {
        if let Some(immune_tag) = self.immune_blocks
            && block.has_tag(immune_tag)
        {
            return None;
        }
        if block.default_state.is_air() && fluid.is_empty {
            None
        } else {
            Some(fluid.blast_resistance.max(block.blast_resistance))
        }
    }

    fn should_block_explode(
        &self,
        _explosion: &Explosion,
        _world: &World,
        _pos: &BlockPos,
        block: &Block,
        _power: f32,
    ) -> bool {
        if !self.damages_blocks {
            return false;
        }
        if let Some(immune_tag) = self.immune_blocks
            && block.has_tag(immune_tag)
        {
            return false;
        }
        true
    }

    fn should_damage_entity(&self, _explosion: &Explosion, _entity: &dyn EntityBase) -> bool {
        self.damages_entities
    }

    fn get_knockback_multiplier(&self, _entity: &dyn EntityBase) -> f32 {
        self.knockback_multiplier.unwrap_or(1.0)
    }
}

/// The loaded chunks around an explosion, looked up once. Its rays and exposure checks read
/// blocks through them instead of finding the chunk in the level for every block.
pub(crate) struct ExplosionChunks<'w> {
    world: &'w World,
    min_x: i32,
    min_z: i32,
    width: i32,
    depth: i32,
    chunks: Vec<Option<Arc<ChunkData>>>,
    cache: Option<BlockCache>,
}

/// Block states read during one pass, in a cube around the explosion. Each cell holds the
/// pass stamp in its high half and the state in its low half: a cell from an earlier pass is
/// stale, so starting a pass forgets everything without clearing the cube. A pass is a stretch
/// in which nothing can change a block: the ray march, or one entity's exposure.
struct BlockCache {
    origin: [i32; 3],
    side: i32,
    cells: Vec<AtomicU64>,
    stamp: AtomicU32,
}

impl BlockCache {
    /// Cubes past this side read the chunks directly, rather than allocate a large cube.
    const MAX_SIDE: i32 = 64;

    fn new(center: Vector3<f64>, radius: f64) -> Option<Self> {
        let radius = radius.ceil() as i32;
        let side = 2 * radius + 1;
        if side > Self::MAX_SIDE {
            return None;
        }
        let at = |v: f64| v.floor() as i32 - radius;
        Some(Self {
            origin: [at(center.x), at(center.y), at(center.z)],
            side,
            cells: (0..side * side * side).map(|_| AtomicU64::new(0)).collect(),
            stamp: AtomicU32::new(1),
        })
    }

    fn cell(&self, position: &BlockPos) -> Option<&AtomicU64> {
        let offset = |axis: usize, v: i32| {
            let d = v - self.origin[axis];
            (0..self.side).contains(&d).then_some(d)
        };
        let x = offset(0, position.0.x)?;
        let y = offset(1, position.0.y)?;
        let z = offset(2, position.0.z)?;
        self.cells
            .get(((y * self.side + z) * self.side + x) as usize)
    }

    fn next_pass(&self) {
        let stamp = self.stamp.load(Relaxed);
        if stamp == u32::MAX {
            for cell in &self.cells {
                cell.store(0, Relaxed);
            }
            self.stamp.store(1, Relaxed);
        } else {
            self.stamp.store(stamp + 1, Relaxed);
        }
    }
}

impl<'w> ExplosionChunks<'w> {
    /// The chunks within `radius` blocks of `center`, horizontally.
    pub(crate) fn around(world: &'w World, center: Vector3<f64>, radius: f64) -> Self {
        let chunk_of = |v: f64| (v.floor() as i32) >> 4;
        let (min_x, max_x) = (chunk_of(center.x - radius), chunk_of(center.x + radius));
        let (min_z, max_z) = (chunk_of(center.z - radius), chunk_of(center.z + radius));
        let (width, depth) = (max_x - min_x + 1, max_z - min_z + 1);
        let mut chunks = Vec::with_capacity((width * depth).max(0) as usize);
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                chunks.push(
                    world
                        .level
                        .read_chunk_sync(&Vector2::new(x, z), std::clone::Clone::clone),
                );
            }
        }
        Self {
            world,
            min_x,
            min_z,
            width,
            depth,
            chunks,
            cache: BlockCache::new(center, radius),
        }
    }

    /// Starts a pass: blocks may have changed since the previous one, so none of its reads
    /// are reused.
    fn next_pass(&self) {
        if let Some(cache) = &self.cache {
            cache.next_pass();
        }
    }

    /// The block state at `position`, air outside the build limit and in unloaded chunks,
    /// like `World::get_block_state_id`.
    fn state_id(&self, position: &BlockPos) -> BlockStateId {
        let Some((cache, cell)) = self
            .cache
            .as_ref()
            .and_then(|cache| Some((cache, cache.cell(position)?)))
        else {
            return self.read_state_id(position);
        };
        let stamp = u64::from(cache.stamp.load(Relaxed));
        let cached = cell.load(Relaxed);
        if cached >> 32 == stamp {
            return BlockStateId::new_or_air(cached as u32);
        }
        let id = self.read_state_id(position);
        cell.store(stamp << 32 | u64::from(id.as_u32()), Relaxed);
        id
    }

    fn read_state_id(&self, position: &BlockPos) -> BlockStateId {
        if !self.world.is_in_build_limit(*position) {
            return Block::AIR.default_state.id;
        }
        let (chunk, relative) = position.chunk_and_chunk_relative_position();
        let (dx, dz) = (chunk.x - self.min_x, chunk.y - self.min_z);
        if !(0..self.width).contains(&dx) || !(0..self.depth).contains(&dz) {
            return self.world.get_block_state_id(position);
        }
        self.chunks[(dz * self.width + dx) as usize]
            .as_ref()
            .and_then(|chunk| {
                chunk.section.get_block_absolute_y(
                    relative.x as usize,
                    position.0.y,
                    relative.z as usize,
                )
            })
            .unwrap_or(Block::AIR.default_state.id)
    }
}

impl BlockAccessor for ExplosionChunks<'_> {
    fn get_block(&self, position: &BlockPos) -> &'static Block {
        Block::from_state_id(self.state_id(position))
    }

    fn get_block_state(&self, position: &BlockPos) -> &'static BlockState {
        BlockState::from_id(self.state_id(position))
    }

    fn get_block_state_id(&self, position: &BlockPos) -> BlockStateId {
        self.state_id(position)
    }

    fn get_block_and_state(&self, position: &BlockPos) -> (&'static Block, &'static BlockState) {
        BlockState::from_id_with_block(self.state_id(position))
    }
}

/// How a block slows a ray down.
#[derive(Clone, Copy)]
enum RayResistance {
    /// Air without fluid: the ray only pays its step and never explodes it.
    Empty,
    /// A block the calculator gives no resistance: free, but it can explode.
    Free,
    Resists(f32),
}

/// What a ray learned about the block it is in, reused while its steps stay in that block.
struct RayCell {
    pos: BlockPos,
    block: &'static Block,
    resistance: RayResistance,
    protects_rail: bool,
    /// Already in the exploded positions, from an earlier step of this ray.
    added: bool,
}

pub struct Explosion {
    power: f32,
    pos: Vector3<f64>,
    block_interaction: BlockInteraction,
    damage_calculator: Option<Arc<dyn ExplosionDamageCalculator>>,
    preserve_rails: bool,
}

impl Explosion {
    #[must_use]
    pub const fn new(power: f32, pos: Vector3<f64>, block_interaction: BlockInteraction) -> Self {
        Self {
            power,
            pos,
            block_interaction,
            damage_calculator: None,
            preserve_rails: false,
        }
    }

    #[must_use]
    pub fn with_damage_calculator(
        mut self,
        calculator: Arc<dyn ExplosionDamageCalculator>,
    ) -> Self {
        self.damage_calculator = Some(calculator);
        self
    }

    #[must_use]
    pub const fn preserving_rails(mut self) -> Self {
        self.preserve_rails = true;
        self
    }

    fn protects_rail(&self, world: &World, pos: &BlockPos, block: &Block) -> bool {
        self.preserve_rails && (Self::is_rail(block) || Self::is_rail(world.get_block(&pos.up())))
    }

    fn is_rail(block: &Block) -> bool {
        block.id == Block::RAIL.id
            || block.id == Block::POWERED_RAIL.id
            || block.id == Block::DETECTOR_RAIL.id
            || block.id == Block::ACTIVATOR_RAIL.id
    }

    /// Vanilla `calculateExplodedPositions`, shuffled like `interactWithBlocks`.
    fn get_blocks_to_destroy(&self, world: &World, blocks: &ExplosionChunks<'_>) -> Vec<BlockPos> {
        // TODO: vanilla rolls from `level.random`; same odds, not seed-reproducible.
        let positions = self.exploded_positions(world, blocks, rand::random::<f32>);
        let mut positions: Vec<_> = positions.into_iter().collect();
        // TODO: vanilla shuffles with `level.random`, same odds, not seed-reproducible.
        positions.shuffle(&mut rand::rng());
        positions
    }

    /// The ray march of `calculateExplodedPositions`; `ray_roll` gives each ray's random draw.
    ///
    /// A ray takes steps of 0.3, about three per block. A step in the block the previous step
    /// was in costs what that one did (blocks don't change while rays march), so the block,
    /// its fluid and its resistance are read once per block, not once per step, as in Horizon.
    fn exploded_positions(
        &self,
        world: &World,
        blocks: &ExplosionChunks<'_>,
        mut ray_roll: impl FnMut() -> f32,
    ) -> FxHashSet<BlockPos> {
        let mut positions = FxHashSet::default();

        let default_calc = DefaultExplosionDamageCalculator;
        let calc: &dyn ExplosionDamageCalculator = match &self.damage_calculator {
            Some(c) => c.as_ref(),
            None => &default_calc,
        };
        blocks.next_pass();

        for x in 0..16 {
            for y in 0..16 {
                for z in 0..16 {
                    if x > 0 && x < 15 && y > 0 && y < 15 && z > 0 && z < 15 {
                        continue;
                    }

                    let mut dir_x = f64::from(x) / 7.5 - 1.0;
                    let mut dir_y = f64::from(y) / 7.5 - 1.0;
                    let mut dir_z = f64::from(z) / 7.5 - 1.0;

                    let length = (dir_x * dir_x + dir_y * dir_y + dir_z * dir_z).sqrt();
                    dir_x /= length;
                    dir_y /= length;
                    dir_z /= length;

                    let mut pos_x = self.pos.x;
                    let mut pos_y = self.pos.y;
                    let mut pos_z = self.pos.z;

                    let random_val = ray_roll();
                    let mut h = self.power * random_val.mul_add(0.6, 0.7);
                    let mut cell: Option<RayCell> = None;

                    while h > 0.0 {
                        let block_pos = BlockPos::floored(pos_x, pos_y, pos_z);

                        if !world.is_in_build_limit(block_pos) {
                            break;
                        }

                        if cell.as_ref().is_some_and(|cell| cell.pos != block_pos) {
                            cell = None;
                        }
                        let cell = cell.get_or_insert_with(|| {
                            self.explosion_cell(world, blocks, calc, block_pos)
                        });

                        if !matches!(cell.resistance, RayResistance::Empty) {
                            if let RayResistance::Resists(resistance) = cell.resistance {
                                h -= (resistance + 0.3) * 0.3;
                            }

                            if h > 0.0
                                && !cell.added
                                && !cell.protects_rail
                                && calc.should_block_explode(self, world, &block_pos, cell.block, h)
                            {
                                positions.insert(block_pos);
                                cell.added = true;
                            }
                        }

                        pos_x += dir_x * 0.3;
                        pos_y += dir_y * 0.3;
                        pos_z += dir_z * 0.3;
                        h -= 0.225_000_01;
                    }
                }
            }
        }
        positions
    }

    /// Reads the block a ray step is in: its resistance to this explosion and whether the
    /// rails rule spares it.
    fn explosion_cell(
        &self,
        world: &World,
        blocks: &ExplosionChunks<'_>,
        calc: &dyn ExplosionDamageCalculator,
        block_pos: BlockPos,
    ) -> RayCell {
        let state_id = blocks.state_id(&block_pos);
        let (block, state) = BlockState::from_id_with_block(state_id);
        let (_fluid, fluid_state) = Fluid::fluid_state_of(state_id);

        if state.is_air() && fluid_state.is_empty {
            return RayCell {
                pos: block_pos,
                block,
                resistance: RayResistance::Empty,
                protects_rail: false,
                added: false,
            };
        }

        let protects_rail = self.protects_rail(world, &block_pos, block);
        let resistance = if protects_rail {
            Some(0.0)
        } else {
            calc.get_block_explosion_resistance(self, world, &block_pos, block, &fluid_state)
        };

        RayCell {
            pos: block_pos,
            block,
            resistance: resistance.map_or(RayResistance::Free, RayResistance::Resists),
            protects_rail,
            added: false,
        }
    }

    fn damage_entities(&self, world: &Arc<World>, blocks: &ExplosionChunks<'_>) {
        // Explosion is too small
        if self.power < 1.0e-5 {
            return;
        }

        let radius = self.power as f64 * 2.0;
        let min_x = (self.pos.x - radius - 1.0).floor() as i32;
        let max_x = (self.pos.x + radius + 1.0).floor() as i32;
        let min_y = (self.pos.y - radius - 1.0).floor() as i32;
        let max_y = (self.pos.y + radius + 1.0).floor() as i32;
        let min_z = (self.pos.z - radius - 1.0).floor() as i32;
        let max_z = (self.pos.z + radius + 1.0).floor() as i32;

        let search_box = BoundingBox::new(
            Vector3::new(min_x as f64, min_y as f64, min_z as f64),
            Vector3::new(max_x as f64, max_y as f64, max_z as f64),
        );

        let entities = world.get_all_at_box(&search_box);

        let default_calc = DefaultExplosionDamageCalculator;
        let calc: &dyn ExplosionDamageCalculator = match &self.damage_calculator {
            Some(c) => c.as_ref(),
            None => &default_calc,
        };

        for entity_base in entities {
            if entity_base.is_immune_to_explosion() {
                continue;
            }

            // Skip spectators (no damage, no knockback)
            if entity_base.is_spectator() {
                continue;
            }

            let entity = entity_base.get_entity();

            let distance = (entity.pos.load().squared_distance_to_vec(&self.pos)).sqrt() / radius;
            if distance > 1.0 {
                continue;
            }

            let should_damage = calc.should_damage_entity(self, entity_base.as_ref());
            let knockback_multiplier = calc.get_knockback_multiplier(entity_base.as_ref()) as f64;

            let exposure = if !should_damage && knockback_multiplier == 0.0 {
                0.0
            } else {
                // Hurting or pushing the previous entity may have changed blocks.
                blocks.next_pass();
                Self::calculate_exposure(&self.pos, entity, blocks) as f64
            };

            if exposure == 0.0 {
                continue;
            }

            if should_damage {
                let damage =
                    calc.get_entity_damage_amount(self, entity_base.as_ref(), exposure as f32);
                entity.damage(entity_base.as_ref(), damage, DamageType::EXPLOSION);
            }

            // Calculate and apply knockback
            let dir_pos = if entity.entity_type == &EntityType::TNT {
                entity.pos.load()
            } else {
                entity.get_eye_pos()
            };
            let direction = (dir_pos - self.pos).normalize();

            let knockback_power = (1.0 - distance) * exposure * knockback_multiplier;
            let knockback = direction * knockback_power;
            // Vanilla `ServerExplosion.hurtEntities`: creative flyers get no knockback.
            if entity_base
                .get_player()
                .is_some_and(|player| player.is_creative() && player.is_flying())
            {
                continue;
            }
            entity.add_velocity(knockback);
        }
    }

    fn calculate_exposure(
        explosion_pos: &Vector3<f64>,
        entity: &Entity,
        blocks: &(impl BlockAccessor + ?Sized),
    ) -> f32 {
        let bbox = entity.bounding_box.load();

        let step_x = 1.0 / ((bbox.max.x - bbox.min.x) * 2.0 + 1.0);
        let step_y = 1.0 / ((bbox.max.y - bbox.min.y) * 2.0 + 1.0);
        let step_z = 1.0 / ((bbox.max.z - bbox.min.z) * 2.0 + 1.0);

        if step_x < 0.0 || step_y < 0.0 || step_z < 0.0 {
            return 0.0;
        }

        let offset_x = (1.0 - (1.0 / step_x).floor() * step_x) / 2.0;
        let offset_z = (1.0 - (1.0 / step_z).floor() * step_z) / 2.0;

        let mut visible_points = 0;
        let mut total_points = 0;

        let mut k = 0.0;
        while k <= 1.0 {
            let mut l = 0.0;
            while l <= 1.0 {
                let mut m = 0.0;
                while m <= 1.0 {
                    let n = bbox.min.x + (bbox.max.x - bbox.min.x) * k;
                    let o = bbox.min.y + (bbox.max.y - bbox.min.y) * l;
                    let p = bbox.min.z + (bbox.max.z - bbox.min.z) * m;

                    let vec3d = Vector3::new(n + offset_x, o, p + offset_z);

                    if World::raycast_blocks(blocks, vec3d, *explosion_pos, |pos, accessor| {
                        let state = accessor.get_block_state(pos);
                        !state.is_air() && !state.collision_shapes.is_empty()
                    })
                    .is_none()
                    {
                        visible_points += 1;
                    }

                    total_points += 1;
                    m += step_z;
                }
                l += step_y;
            }
            k += step_x;
        }

        if total_points == 0 {
            return 0.0;
        }

        visible_points as f32 / total_points as f32
    }

    /// Returns the removed block count
    pub fn explode(&self, world: &Arc<World>) -> u32 {
        // Vanilla collects the positions before `hurtEntities`: a crystal set off by the damage
        // must not change which blocks this explosion breaks.
        // Covers the rays (at most 1.74 × power long) and the entity search box (2 × power + 1).
        let chunks = ExplosionChunks::around(world, self.pos, f64::from(self.power) * 2.0 + 2.0);
        let blocks = self.get_blocks_to_destroy(world, &chunks);
        self.damage_entities(world, &chunks);
        drop(chunks);

        match self.block_interaction {
            BlockInteraction::Keep => 0,
            BlockInteraction::TriggerBlock => {
                for pos in &blocks {
                    let block = world.get_block(pos);
                    let pumpkin_block = world.block_registry.get_pumpkin_block(block.id);
                    if let Some(pumpkin_block) = pumpkin_block {
                        pumpkin_block.explode(ExplodeArgs {
                            world,
                            block,
                            position: pos,
                        });
                    }
                }
                0
            }
            BlockInteraction::Destroy | BlockInteraction::DestroyWithDecay => {
                let center_pos = BlockPos::floored(self.pos.x, self.pos.y, self.pos.z);
                let mut event =
                    crate::plugin::api::events::block::block_explode::BlockExplodeEvent::new(
                        center_pos,
                        if self.power > 0.0 {
                            1.0 / self.power
                        } else {
                            1.0
                        },
                    );
                if let Some(server) = world.server.upgrade() {
                    server.plugin_manager.fire_blocking(&server, &mut event);
                }
                if event.cancelled {
                    return 0;
                }

                let decay_drops = self.block_interaction == BlockInteraction::DestroyWithDecay;
                let explosion_radius = decay_drops.then_some(self.power);

                for pos in &blocks {
                    let (block, state) = world.get_block_and_state(pos);
                    if state.is_air() {
                        continue;
                    }
                    let pumpkin_block = world.block_registry.get_pumpkin_block(block.id);

                    if pumpkin_block.is_none_or(|s| s.should_drop_items_on_explosion()) {
                        let is_raining = world.is_raining();
                        let is_thundering = world.is_thundering();
                        let params = LootContextParameters {
                            block_state: Some(state),
                            explosion_radius,
                            position: Some(pumpkin_util::math::vector3::Vector3::new(
                                pos.0.x as f64,
                                pos.0.y as f64,
                                pos.0.z as f64,
                            )),
                            world_time: world.level_info.load().day_time as u64,
                            is_raining: Some(is_raining),
                            is_thundering: Some(is_thundering),
                            ..Default::default()
                        };
                        drop_loot(world, block, pos, false, &params);
                    }

                    world.set_block_state(pos, BlockStateId::AIR, BlockFlags::NOTIFY_ALL);
                    world.close_container_screens_at(pos);

                    if let Some(pumpkin_block) = pumpkin_block {
                        pumpkin_block.explode(ExplodeArgs {
                            world,
                            block,
                            position: pos,
                        });
                    }
                }
                // TODO: fire
                blocks.len() as u32
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Explosion;
    use pumpkin_data::Block;

    #[test]
    fn tnt_minecart_rail_protection_covers_every_rail_type() {
        for rail in [
            &Block::RAIL,
            &Block::POWERED_RAIL,
            &Block::DETECTOR_RAIL,
            &Block::ACTIVATOR_RAIL,
        ] {
            assert!(Explosion::is_rail(rail));
        }
        assert!(!Explosion::is_rail(&Block::STONE));
    }
}
