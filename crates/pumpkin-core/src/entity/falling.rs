use pumpkin_data::Block;
use pumpkin_data::BlockStateId;
use pumpkin_data::block_properties::is_air;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_protocol::java::client::play::CBlockUpdate;
use pumpkin_util::math::{get_section_cord, position::BlockPos, vector2::Vector2};
use pumpkin_world::chunk::palette::{BlockPalette, PalettedContainer};
use pumpkin_world::world::BlockFlags;
use std::sync::{Arc, atomic::Ordering};

use crate::{
    block::{blocks::falling::FallingBlock, registry::can_replace_with_other_block},
    entity::{Entity, EntityBase, living::LivingEntity},
    server::Server,
    world::{World, entity_islands::AuditedReach},
};

pub struct FallingEntity {
    entity: Entity,
    block_state_id: BlockStateId,
}

impl FallingEntity {
    pub const fn new(mut entity: Entity, block_state_id: BlockStateId) -> Self {
        entity.blocks_building = true;
        Self {
            entity,
            block_state_id,
        }
    }

    /// Replaced the current Block and Spawns a new Falling one (synchronous)
    pub fn replace_spawn(world: &Arc<World>, position: BlockPos, block_state: BlockStateId) {
        // Replace the original block, TODO: use fluid state
        world.set_block_state(
            &position,
            Block::AIR.default_state.id,
            BlockFlags::NOTIFY_ALL,
        );

        let position = position.0.to_f64().add_raw(0.5, 0.0, 0.5);
        let entity = Entity::new(world.clone(), position, &EntityType::FALLING_BLOCK);
        entity
            .data
            .store(block_state.as_u32() as i32, Ordering::Relaxed);
        let entity = Arc::new(Self::new(entity, block_state));
        world.spawn_entity_non_save(entity);
    }

    /// Checks whether every block in `[min_x..=max_x, min_y..=max_y, min_z..=max_z]`
    /// lies inside a single loaded chunk and is air, using one chunk lock and
    /// skipping homogeneous air sections in O(1).
    fn single_chunk_all_air(
        world: &World,
        min_x: i32,
        max_x: i32,
        min_y: i32,
        max_y: i32,
        min_z: i32,
        max_z: i32,
    ) -> bool {
        let cx = get_section_cord(min_x);
        let cz = get_section_cord(min_z);
        if get_section_cord(max_x) != cx || get_section_cord(max_z) != cz {
            return false;
        }
        world
            .level
            .read_chunk_sync(&Vector2::new(cx, cz), |chunk| {
                let chunk_min_y = chunk.section.min_y;
                let max_valid_y =
                    chunk_min_y + (chunk.section.count * BlockPalette::SIZE) as i32 - 1;
                let clamped_min_y = min_y.max(chunk_min_y);
                let clamped_max_y = max_y.min(max_valid_y);
                if clamped_min_y > clamped_max_y {
                    return true;
                }
                let sections = chunk
                    .section
                    .block_sections
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let first_sec = (clamped_min_y - chunk_min_y) as usize / BlockPalette::SIZE;
                let last_sec = (clamped_max_y - chunk_min_y) as usize / BlockPalette::SIZE;
                let x_lo = (min_x & 15) as usize;
                let x_hi = (max_x & 15) as usize;
                let z_lo = (min_z & 15) as usize;
                let z_hi = (max_z & 15) as usize;
                for (sec_idx, section) in sections
                    .iter()
                    .enumerate()
                    .take(last_sec + 1)
                    .skip(first_sec)
                {
                    match section {
                        PalettedContainer::Homogeneous(state_id) => {
                            if !is_air(*state_id) {
                                return false;
                            }
                        }
                        PalettedContainer::Heterogeneous(_) => {
                            let sec_base_y = chunk_min_y + (sec_idx * BlockPalette::SIZE) as i32;
                            let y_lo = (clamped_min_y - sec_base_y).max(0) as usize;
                            let y_hi = (clamped_max_y - sec_base_y)
                                .min(BlockPalette::SIZE as i32 - 1)
                                as usize;
                            for y in y_lo..=y_hi {
                                for z in z_lo..=z_hi {
                                    for x in x_lo..=x_hi {
                                        if !is_air(section.get(x, y, z)) {
                                            return false;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                true
            })
            .unwrap_or(false)
    }

    fn is_free_falling_in_air(
        &self,
        world: &World,
        velo: pumpkin_util::math::vector3::Vector3<f64>,
    ) -> bool {
        let entity = &self.entity;
        if velo.length_squared() == 0.0
            || entity.no_physics.load(Ordering::Relaxed)
            || entity.movement_multiplier.load().length_squared() > 1.0e-7
        {
            return false;
        }
        let swept = entity.bounding_box.load().stretch(velo);
        if world.sublevels_may_intersect(&swept) {
            return false;
        }
        let min = BlockPos::floored_v(swept.min.add_raw(0.0, -0.50001, 0.0));
        let max = swept.max_block_pos();
        Self::single_chunk_all_air(world, min.0.x, max.0.x, min.0.y, max.0.y, min.0.z, max.0.z)
    }
}

impl EntityBase for FallingEntity {
    fn audited_reach(&self) -> Option<AuditedReach> {
        let entity = &self.entity;
        let world = entity.world.load();
        let mut velo = entity.velocity.load();
        velo.y -= self.get_gravity();
        let free_fall = self.is_free_falling_in_air(&world, velo);
        Some(AuditedReach {
            bounding_box: entity.bounding_box.load(),
            motion: (velo.x.hypot(velo.z), velo.y.abs()),
            entities: crate::world::entity_islands::NO_ENTITY_REACH,
            players: 0.0,
            block_reads: 1.0,
            route: None,
            changes_blocks: !free_fall,
            global: false,
            pushable: false,
            links: crate::world::entity_islands::links_of(self),
        })
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        let entity = &self.entity;
        let mut velo = entity.velocity.load();
        velo.y -= self.get_gravity();

        let world = entity.world.load();
        if self.is_free_falling_in_air(&world, velo) {
            entity.vertical_collision.store(false, Ordering::Relaxed);
            entity.horizontal_collision.store(false, Ordering::Relaxed);
            entity.on_ground.store(false, Ordering::Relaxed);
            entity.supporting_block_pos.store(None);
            entity.move_pos(velo);
            entity.velocity.store(velo.multiply(0.98, 0.98, 0.98));
            return;
        }

        entity.velocity.store(velo);

        entity.move_entity(caller, velo);
        entity.tick_block_collisions(caller);
        if entity.on_ground.load(Ordering::Relaxed) {
            entity.velocity.store(velo.multiply(0.7, -0.5, 0.7));
            let landing_pos = self.entity.block_pos.load();
            let (current_block, current_state) = world.get_block_and_state(&landing_pos);
            // Vanilla waits until a piston has finished moving a block through the landing cell.
            if current_block != &Block::MOVING_PISTON {
                let mut state_id = self.block_state_id;
                let block = Block::from_state_id(state_id);
                let (below_block, below_state) = world.get_block_and_state(&landing_pos.down());
                let may_replace = can_replace_with_other_block(current_block, current_state);
                let would_continue_falling =
                    FallingBlock::can_fall_through(below_state, below_block);
                let would_survive = world.block_registry.can_place_at(
                    None,
                    Some(&**world),
                    &**world,
                    None,
                    block,
                    state_id.to_state(),
                    &landing_pos,
                    None,
                    None,
                ) && !would_continue_falling;
                if may_replace && would_survive {
                    if block.has_tag(&tag::Block::MINECRAFT_CONCRETE_POWDER)
                        && FallingBlock::should_solidify(&**world, &landing_pos)
                        && let Some(name) = block.name.strip_suffix("_powder")
                        && let Some(concrete) = Block::from_name(name)
                    {
                        state_id = concrete.default_state.id;
                    }
                    world.set_block_state(&landing_pos, state_id, BlockFlags::NOTIFY_ALL);
                    // Outside World::tick's batched flush, send the block update before the despawn
                    // so watchers do not see a 1-tick invisible block gap.
                    if !world.entity_tracker.is_removal_batch_active()
                        && world
                            .entity_tracker
                            .is_tracked_by_any_player(entity.entity_id)
                    {
                        let placed = world.get_block_state_id(&landing_pos);
                        world.send_to_tracking_players(
                            entity,
                            &CBlockUpdate::new(landing_pos, (placed.as_u32() as i32).into()),
                        );
                    }
                } else if world.level_info.load().game_rules.entity_drops
                    && let Some(item) = Item::from_id(block.item_id)
                {
                    entity.spawn_at_location(ItemStack::new(1, item));
                }
                self.entity.remove();
            }
        }

        entity.velocity.store(velo.multiply(0.98, 0.98, 0.98));
    }

    fn init_data_tracker(&self) {
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::falling_block::BLOCK_POS,
            self.entity.block_pos.load(),
        );
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }
    fn damage(&self, _caller: &dyn EntityBase, _amount: f32, _damage_type: DamageType) -> bool {
        false
    }

    fn get_gravity(&self) -> f64 {
        0.04
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::ai::test_support;
    use pumpkin_world::chunk::ChunkData;
    use pumpkin_world::tick::TickPriority;

    #[tokio::test]
    async fn parallel_falling_sand_stack_lands_and_handles_special_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = test_support::server(&folder).await?;
        let world = server.worlds.load()[0].clone();

        for cx in 0..=1 {
            for cz in 0..=1 {
                let cp = Vector2::new(cx, cz);
                world
                    .level
                    .loaded_chunks
                    .insert(cp, ChunkData::empty_sync(cx, cz));
                world
                    .forced_chunks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(cp);
            }
        }
        world.update_active_chunks();

        let silent = BlockFlags::SKIP_BLOCK_ADDED_CALLBACK | BlockFlags::UPDATE_KNOWN_SHAPE;
        for x in 0..8 {
            for z in 0..8 {
                world.set_block_state(
                    &BlockPos::new(x, 40, z),
                    Block::STONE.default_state.id,
                    silent,
                );
            }
        }
        // 8x8x3 = 192 falling sand blocks spanning enough entities to trigger parallel islands.
        for y in 60..63 {
            for x in 0..8 {
                for z in 0..8 {
                    world.set_block_state(
                        &BlockPos::new(x, y, z),
                        Block::SAND.default_state.id,
                        silent,
                    );
                }
            }
        }
        // Place a torch at (10, 41, 10) over stone and drop a sand block onto it -> breaks into item.
        world.set_block_state(
            &BlockPos::new(10, 40, 10),
            Block::STONE.default_state.id,
            silent,
        );
        world.set_block_state(
            &BlockPos::new(10, 41, 10),
            Block::TORCH.default_state.id,
            silent,
        );
        world.set_block_state(
            &BlockPos::new(10, 60, 10),
            Block::SAND.default_state.id,
            silent,
        );
        // Place water adjacent to (12, 41, 10) and drop white concrete powder -> hardens to white concrete.
        world.set_block_state(
            &BlockPos::new(12, 40, 10),
            Block::STONE.default_state.id,
            silent,
        );
        world.set_block_state(
            &BlockPos::new(13, 41, 10),
            Block::WATER.default_state.id,
            silent,
        );
        world.set_block_state(
            &BlockPos::new(12, 60, 10),
            Block::WHITE_CONCRETE_POWDER.default_state.id,
            silent,
        );

        for x in 0..8 {
            for z in 0..8 {
                world.schedule_block_tick(
                    &Block::SAND,
                    BlockPos::new(x, 60, z),
                    2,
                    TickPriority::Normal,
                );
            }
        }
        world.schedule_block_tick(
            &Block::SAND,
            BlockPos::new(10, 60, 10),
            2,
            TickPriority::Normal,
        );
        world.schedule_block_tick(
            &Block::WHITE_CONCRETE_POWDER,
            BlockPos::new(12, 60, 10),
            2,
            TickPriority::Normal,
        );

        for _ in 0..60 {
            world.tick(&server);
        }

        let mut landed_sand = 0usize;
        for y in 41..44 {
            for x in 0..8 {
                for z in 0..8 {
                    if world.get_block(&BlockPos::new(x, y, z)) == &Block::SAND {
                        landed_sand += 1;
                    }
                }
            }
        }
        assert_eq!(landed_sand, 192);
        assert_eq!(world.get_block(&BlockPos::new(10, 41, 10)), &Block::TORCH);
        assert!(
            world
                .entities
                .load()
                .iter()
                .any(|e| e.get_entity().entity_type == &EntityType::ITEM),
            "sand landing on a torch should drop as an item"
        );
        assert_eq!(
            world.get_block(&BlockPos::new(12, 41, 10)),
            &Block::WHITE_CONCRETE
        );
        assert!(
            world
                .entities
                .load()
                .iter()
                .all(|e| e.get_entity().entity_type != &EntityType::FALLING_BLOCK),
            "all falling blocks should have settled"
        );

        world.level.shutdown().await;
        Ok(())
    }
}
