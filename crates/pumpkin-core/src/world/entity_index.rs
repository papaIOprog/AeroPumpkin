use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use arc_swap::ArcSwap;
use crossbeam::atomic::AtomicCell;
use dashmap::DashMap;
use pumpkin_data::entity::EntityType;
use pumpkin_util::math::boundingbox::BoundingBox;
use rustc_hash::{FxBuildHasher, FxHashMap};
use uuid::Uuid;

use crate::entity::EntityBase;
use crate::entity::player::Player;

type Registry = Vec<Arc<dyn EntityBase>>;
type PlayerRegistry = Vec<Arc<Player>>;
type Cell = [i32; 3];

const CELL_SIZE: f64 = 4.0;
// This limits index allocation, not entity size or query coverage.
const MAX_ENTITY_CELLS: u64 = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CellRange {
    min: Cell,
    max: Cell,
}

impl CellRange {
    fn of(area: &BoundingBox) -> Option<Self> {
        let min = [area.min.x, area.min.y, area.min.z];
        let max = [area.max.x, area.max.y, area.max.z];
        if min
            .iter()
            .zip(max)
            .any(|(min, max)| !min.is_finite() || !max.is_finite() || *min > max)
        {
            return None;
        }
        Some(Self {
            min: min.map(|n| (n / CELL_SIZE).floor() as i32),
            max: max.map(|n| (n / CELL_SIZE).floor() as i32),
        })
    }

    fn count(self) -> u64 {
        self.min
            .into_iter()
            .zip(self.max)
            .fold(1u64, |count, (min, max)| {
                count.saturating_mul((i64::from(max) - i64::from(min) + 1) as u64)
            })
    }

    fn cells(self) -> impl Iterator<Item = Cell> {
        (self.min[0]..=self.max[0]).flat_map(move |x| {
            (self.min[1]..=self.max[1])
                .flat_map(move |y| (self.min[2]..=self.max[2]).map(move |z| [x, y, z]))
        })
    }

    fn contains(self, cell: Cell) -> bool {
        (0..3).all(|axis| self.min[axis] <= cell[axis] && cell[axis] <= self.max[axis])
    }
}

struct IndexEntry {
    entity: Arc<dyn EntityBase>,
    order: AtomicU64,
    uuid: Uuid,
    entity_type: &'static EntityType,
    /// Copy of each entity's bounds, so exact tests skip the entity itself.
    bounds: AtomicCell<BoundingBox>,
    range: AtomicCell<Option<CellRange>>,
}

#[derive(Default)]
struct PlayerIndex {
    registry: Weak<PlayerRegistry>,
    slots: FxHashMap<i32, usize>,
    uuids: FxHashMap<Uuid, usize>,
    ranges: Vec<Option<CellRange>>,
    bounds: Vec<AtomicCell<BoundingBox>>,
    cells: FxHashMap<Cell, Vec<usize>>,
    oversized: Vec<usize>,
}

impl PlayerIndex {
    fn matches(&self, registry: &Arc<PlayerRegistry>) -> bool {
        self.registry.as_ptr() == Arc::as_ptr(registry)
    }

    fn rebuild(&mut self, registry: &Arc<PlayerRegistry>) {
        self.slots.clear();
        self.uuids.clear();
        self.ranges.clear();
        self.cells.clear();
        self.oversized.clear();
        self.bounds.clear();
        for (slot, player) in registry.iter().enumerate() {
            let entity = player.get_entity();
            self.slots.insert(entity.entity_id, slot);
            self.uuids.entry(player.gameprofile.id).or_insert(slot);
            let bounds = entity.bounding_box.load();
            self.bounds.push(AtomicCell::new(bounds));
            let range = EntityIndex::entity_range(&bounds);
            self.ranges.push(range);
            self.insert(slot, range);
        }
        self.registry = Arc::downgrade(registry);
    }

    fn insert(&mut self, slot: usize, range: Option<CellRange>) {
        if let Some(range) = range {
            for cell in range.cells() {
                self.cells.entry(cell).or_default().push(slot);
            }
        } else {
            self.oversized.push(slot);
        }
    }

    fn update(&mut self, entity_id: i32, area: &BoundingBox) {
        let Some(&slot) = self.slots.get(&entity_id) else {
            return;
        };
        self.bounds[slot].store(*area);
        let next = EntityIndex::entity_range(area);
        let previous = self.ranges[slot];
        if previous == next {
            return;
        }
        if let Some(previous) = previous {
            for cell in previous.cells() {
                if let std::collections::hash_map::Entry::Occupied(mut entry) =
                    self.cells.entry(cell)
                {
                    entry.get_mut().retain(|member| *member != slot);
                    if entry.get().is_empty() {
                        entry.remove();
                    }
                }
            }
        } else {
            self.oversized.retain(|member| *member != slot);
        }
        self.ranges[slot] = next;
        self.insert(slot, next);
    }

    fn intersects(&self, slot: usize, area: &BoundingBox) -> bool {
        area.intersects(&self.bounds[slot].load())
    }

    fn candidates(&self, area: &BoundingBox) -> Vec<usize> {
        let Some(range) = CellRange::of(area) else {
            return (0..self.bounds.len()).collect();
        };
        let mut slots: Vec<usize> = self.oversized.clone();
        if range.count() <= self.cells.len() as u64 {
            for cell in range.cells() {
                if let Some(members) = self.cells.get(&cell) {
                    slots.extend(members.iter().copied());
                }
            }
        } else {
            for (&cell, members) in &self.cells {
                if range.contains(cell) {
                    slots.extend(members.iter().copied());
                }
            }
        }
        slots.sort_unstable();
        slots.dedup();
        slots
    }
}

/// Live sharded broad phase for the world's non-player entity queries.
pub struct EntityIndex {
    registry_ptr: AtomicUsize,
    registry_weak: RwLock<Weak<Registry>>,
    sync_lock: Mutex<()>,
    batch_depth: AtomicU32,
    snapshot_dirty: AtomicBool,
    next_order: AtomicU64,
    entries: DashMap<i32, IndexEntry, FxBuildHasher>,
    uuids: DashMap<Uuid, i32, FxBuildHasher>,
    cells: DashMap<Cell, Vec<i32>, FxBuildHasher>,
    oversized: RwLock<Vec<i32>>,
    has_oversized: AtomicBool,
    parts: RwLock<Vec<(i32, Weak<dyn EntityBase>)>>,
    has_parts: AtomicBool,
    mobs: RwLock<Vec<(i32, Arc<dyn EntityBase>)>>,
    has_mobs: AtomicBool,
    players: RwLock<PlayerIndex>,
}

impl Default for EntityIndex {
    fn default() -> Self {
        Self {
            registry_ptr: AtomicUsize::new(0),
            registry_weak: RwLock::new(Weak::new()),
            sync_lock: Mutex::new(()),
            batch_depth: AtomicU32::new(0),
            snapshot_dirty: AtomicBool::new(false),
            next_order: AtomicU64::new(0),
            entries: DashMap::with_hasher(FxBuildHasher),
            uuids: DashMap::with_hasher(FxBuildHasher),
            cells: DashMap::with_hasher(FxBuildHasher),
            oversized: RwLock::new(Vec::new()),
            has_oversized: AtomicBool::new(false),
            parts: RwLock::new(Vec::new()),
            has_parts: AtomicBool::new(false),
            mobs: RwLock::new(Vec::new()),
            has_mobs: AtomicBool::new(false),
            players: RwLock::new(PlayerIndex::default()),
        }
    }
}

impl EntityIndex {
    fn entity_range(area: &BoundingBox) -> Option<CellRange> {
        CellRange::of(area).filter(|range| range.count() <= MAX_ENTITY_CELLS)
    }

    fn set_registry_marker(&self, registry: &Arc<Registry>) {
        *self
            .registry_weak
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(registry);
        self.registry_ptr
            .store(Arc::as_ptr(registry) as usize, Ordering::Release);
    }

    fn matches_registry(&self, registry: &Arc<Registry>) -> bool {
        let ptr = Arc::as_ptr(registry) as usize;
        if self.registry_ptr.load(Ordering::Acquire) != ptr {
            return false;
        }
        self.registry_weak
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ptr() as usize
            == ptr
    }

    fn ensure_synced(&self, entities: &ArcSwap<Registry>) {
        if self.batch_depth.load(Ordering::Acquire) > 0 {
            return;
        }
        let registry = entities.load();
        if self.registry_ptr.load(Ordering::Acquire) == Arc::as_ptr(&registry) as usize {
            return;
        }
        drop(registry);
        let _guard = self
            .sync_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.batch_depth.load(Ordering::Acquire) > 0 {
            return;
        }
        let registry = entities.load_full();
        if !self.matches_registry(&registry) {
            self.rebuild_locked(&registry);
        }
    }

    fn rebuild_locked(&self, registry: &Arc<Registry>) {
        self.entries.clear();
        self.uuids.clear();
        self.cells.clear();
        self.oversized
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.has_oversized.store(false, Ordering::Release);
        self.parts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.has_parts.store(false, Ordering::Release);
        self.mobs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.has_mobs.store(false, Ordering::Release);
        self.next_order.store(0, Ordering::Relaxed);
        for registered in registry.iter() {
            self.insert_entry(Arc::clone(registered));
        }
        self.set_registry_marker(registry);
    }

    fn insert_into_cells(&self, entity_id: i32, range: Option<CellRange>) {
        if let Some(range) = range {
            for cell in range.cells() {
                self.cells.entry(cell).or_default().push(entity_id);
            }
        } else {
            let mut oversized = self
                .oversized
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            oversized.push(entity_id);
            self.has_oversized.store(true, Ordering::Release);
        }
    }

    fn remove_from_cell(&self, entity_id: i32, cell: Cell) {
        let empty = self.cells.get_mut(&cell).is_some_and(|mut members| {
            if let Some(pos) = members.iter().position(|member| *member == entity_id) {
                members.swap_remove(pos);
            }
            members.is_empty()
        });
        if empty {
            self.cells.remove_if(&cell, |_, members| members.is_empty());
        }
    }

    fn remove_from_cells(&self, entity_id: i32, range: Option<CellRange>) {
        if let Some(range) = range {
            for cell in range.cells() {
                self.remove_from_cell(entity_id, cell);
            }
        } else {
            let mut oversized = self
                .oversized
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = oversized.iter().position(|member| *member == entity_id) {
                oversized.swap_remove(pos);
            }
            if oversized.is_empty() {
                self.has_oversized.store(false, Ordering::Release);
            }
        }
    }

    fn remove_mob_locked(&self, entity_id: i32) {
        if self.has_mobs.load(Ordering::Acquire) {
            let mut mobs = self
                .mobs
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pos) = mobs.iter().position(|(id, _)| *id == entity_id) {
                mobs.swap_remove(pos);
            }
            if mobs.is_empty() {
                self.has_mobs.store(false, Ordering::Release);
            }
        }
    }

    fn insert_entry(&self, registered: Arc<dyn EntityBase>) {
        let entity = registered.get_entity();
        let entity_id = entity.entity_id;
        let uuid = entity.entity_uuid;
        let entity_type = entity.entity_type;
        let bounds = entity.bounding_box.load();
        let range = Self::entity_range(&bounds);

        if let Some((_, old)) = self.entries.remove(&entity_id) {
            self.remove_from_cells(entity_id, old.range.load());
            if self.has_parts.load(Ordering::Acquire) {
                let mut parts = self
                    .parts
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                parts.retain(|(parent, _)| *parent != entity_id);
                if parts.is_empty() {
                    self.has_parts.store(false, Ordering::Release);
                }
            }
            if old.entity.get_mob().is_some() {
                self.remove_mob_locked(entity_id);
            }
        }

        if let Some(mob) = registered.get_mob() {
            {
                let mut mobs = self
                    .mobs
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                mobs.push((entity_id, Arc::clone(&registered)));
                self.has_mobs.store(true, Ordering::Release);
            };
            let mut sub = Vec::new();
            mob.collect_sub_entities(&mut sub);
            if !sub.is_empty() {
                let mut parts = self
                    .parts
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for part in sub {
                    parts.push((entity_id, part));
                }
                self.has_parts.store(true, Ordering::Release);
            }
        }

        let order = self.next_order.fetch_add(1, Ordering::Relaxed);
        // The first in list order wins, like a linear search.
        self.uuids.entry(uuid).or_insert(entity_id);
        self.entries.insert(
            entity_id,
            IndexEntry {
                entity: registered,
                order: AtomicU64::new(order),
                uuid,
                entity_type,
                bounds: AtomicCell::new(bounds),
                range: AtomicCell::new(range),
            },
        );
        self.insert_into_cells(entity_id, range);
    }

    fn remove_entry(&self, entity_id: i32) {
        let Some((_, old)) = self.entries.remove(&entity_id) else {
            return;
        };
        self.remove_from_cells(entity_id, old.range.load());
        self.uuids
            .remove_if(&old.uuid, |_, mapped| *mapped == entity_id);
        if self.has_parts.load(Ordering::Acquire) {
            let mut parts = self
                .parts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            parts.retain(|(parent, _)| *parent != entity_id);
            if parts.is_empty() {
                self.has_parts.store(false, Ordering::Release);
            }
        }
        if old.entity.get_mob().is_some() {
            self.remove_mob_locked(entity_id);
        }
    }

    fn flush_snapshot_locked(&self, entities: &ArcSwap<Registry>) {
        let mut ordered: Vec<(u64, Arc<dyn EntityBase>)> = self
            .entries
            .iter()
            .map(|e| (e.order.load(Ordering::Relaxed), Arc::clone(&e.entity)))
            .collect();
        ordered.sort_unstable_by_key(|(order, _)| *order);
        let next = Arc::new(ordered.into_iter().map(|(_, entity)| entity).collect());
        entities.store(Arc::clone(&next));
        self.set_registry_marker(&next);
    }

    /// Defers rebuilding `world.entities` during concurrent tick phases so spawns and
    /// removals only touch the sharded index in O(1).
    pub fn begin_batch(&self, entities: &ArcSwap<Registry>) {
        self.ensure_synced(entities);
        self.batch_depth.fetch_add(1, Ordering::AcqRel);
    }

    /// Ends a deferred mutation batch and publishes one sorted `world.entities` snapshot
    /// if any entities were added, removed, or reordered.
    pub fn end_batch(&self, entities: &ArcSwap<Registry>) {
        if self.batch_depth.fetch_sub(1, Ordering::AcqRel) == 1
            && self.snapshot_dirty.swap(false, Ordering::AcqRel)
        {
            let _guard = self
                .sync_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.flush_snapshot_locked(entities);
        }
    }

    /// Atomically appends `entity` to `entities` and updates the spatial index in O(1).
    pub fn insert_into(&self, entities: &ArcSwap<Registry>, entity: Arc<dyn EntityBase>) {
        if self.batch_depth.load(Ordering::Acquire) > 0 {
            self.insert_entry(entity);
            self.snapshot_dirty.store(true, Ordering::Release);
            return;
        }
        let _guard = self
            .sync_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = entities.load_full();
        if !self.matches_registry(&current) {
            self.rebuild_locked(&current);
        }
        let mut next_vec = Vec::with_capacity(current.len() + 1);
        next_vec.extend(current.iter().cloned());
        next_vec.push(Arc::clone(&entity));
        let next = Arc::new(next_vec);
        entities.store(Arc::clone(&next));
        self.insert_entry(entity);
        self.set_registry_marker(&next);
    }

    /// Atomically removes every entity with `uuid` from `entities` and the spatial index.
    pub fn remove_by_uuid_from(&self, entities: &ArcSwap<Registry>, uuid: Uuid) {
        if self.batch_depth.load(Ordering::Acquire) > 0 {
            if let Some((_, entity_id)) = self.uuids.remove(&uuid) {
                self.remove_entry(entity_id);
                self.snapshot_dirty.store(true, Ordering::Release);
            }
            return;
        }
        let _guard = self
            .sync_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = entities.load_full();
        if !self.matches_registry(&current) {
            self.rebuild_locked(&current);
        }
        let mut removed_ids = Vec::new();
        let mut next_vec = Vec::with_capacity(current.len());
        for entity in current.iter() {
            let base = entity.get_entity();
            if base.entity_uuid == uuid {
                removed_ids.push(base.entity_id);
            } else {
                next_vec.push(Arc::clone(entity));
            }
        }
        let next = Arc::new(next_vec);
        entities.store(Arc::clone(&next));
        for id in removed_ids {
            self.remove_entry(id);
        }
        self.set_registry_marker(&next);
    }

    /// Atomically removes entities matching `should_remove` from `entities` and the spatial index.
    pub fn remove_where_from(
        &self,
        entities: &ArcSwap<Registry>,
        should_remove: impl Fn(&Arc<dyn EntityBase>) -> bool,
    ) -> Vec<Arc<dyn EntityBase>> {
        let _guard = self
            .sync_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.batch_depth.load(Ordering::Acquire) > 0
            && self.snapshot_dirty.swap(false, Ordering::AcqRel)
        {
            self.flush_snapshot_locked(entities);
        }
        let current = entities.load_full();
        if !self.matches_registry(&current) {
            self.rebuild_locked(&current);
        }
        let mut removed = Vec::new();
        let mut next_vec = Vec::with_capacity(current.len());
        for entity in current.iter() {
            if should_remove(entity) {
                removed.push(Arc::clone(entity));
            } else {
                next_vec.push(Arc::clone(entity));
            }
        }
        let next = Arc::new(next_vec);
        entities.store(Arc::clone(&next));
        for entity in &removed {
            self.remove_entry(entity.get_entity().entity_id);
        }
        self.set_registry_marker(&next);
        removed
    }

    /// Moves entities in `rank` to the tail of `entities` in rank order and updates their index order.
    pub fn reorder_in(&self, entities: &ArcSwap<Registry>, rank: &FxHashMap<i32, usize>) {
        if self.batch_depth.load(Ordering::Acquire) > 0 {
            let mut ids: Vec<(usize, i32)> = rank.iter().map(|(&id, &r)| (r, id)).collect();
            ids.sort_unstable_by_key(|&(r, _)| r);
            for (_, id) in ids {
                if let Some(entry) = self.entries.get(&id) {
                    let next_order = self.next_order.fetch_add(1, Ordering::Relaxed);
                    entry.order.store(next_order, Ordering::Relaxed);
                }
            }
            self.snapshot_dirty.store(true, Ordering::Release);
            return;
        }
        let _guard = self
            .sync_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = entities.load_full();
        if !self.matches_registry(&current) {
            self.rebuild_locked(&current);
        }
        let (mut spawned, mut kept): (Vec<_>, Vec<_>) = current
            .iter()
            .cloned()
            .partition(|entity| rank.contains_key(&entity.get_entity().entity_id));
        spawned.sort_by_key(|entity| rank[&entity.get_entity().entity_id]);
        for entity in &spawned {
            let id = entity.get_entity().entity_id;
            if let Some(entry) = self.entries.get(&id) {
                let next_order = self.next_order.fetch_add(1, Ordering::Relaxed);
                entry.order.store(next_order, Ordering::Relaxed);
            }
        }
        kept.append(&mut spawned);
        let next = Arc::new(kept);
        entities.store(Arc::clone(&next));
        self.set_registry_marker(&next);
    }

    /// Entities in registry order whose type passes `matches` and whose bounds intersect `area`.
    fn intersecting_entities(
        &self,
        area: &BoundingBox,
        matches: impl Fn(&'static EntityType) -> bool,
    ) -> Vec<Arc<dyn EntityBase>> {
        let mut hits: Vec<(u64, i32, Arc<dyn EntityBase>)> = Vec::new();
        let mut consider = |entity_id: i32| {
            if let Some(entry) = self.entries.get(&entity_id)
                && matches(entry.entity_type)
                && area.intersects(&entry.bounds.load())
            {
                hits.push((
                    entry.order.load(Ordering::Relaxed),
                    entity_id,
                    Arc::clone(&entry.entity),
                ));
            }
        };
        if let Some(range) = CellRange::of(area) {
            if self.has_oversized.load(Ordering::Acquire) {
                let oversized = self
                    .oversized
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for &entity_id in oversized.iter() {
                    consider(entity_id);
                }
            }
            if range.count() <= self.cells.len() as u64 {
                for cell in range.cells() {
                    if let Some(members) = self.cells.get(&cell) {
                        for &entity_id in members.value() {
                            consider(entity_id);
                        }
                    }
                }
            } else {
                for entry in &self.cells {
                    if range.contains(*entry.key()) {
                        for &entity_id in entry.value() {
                            consider(entity_id);
                        }
                    }
                }
            }
        } else {
            for entry in &self.entries {
                if matches(entry.entity_type) && area.intersects(&entry.bounds.load()) {
                    hits.push((
                        entry.order.load(Ordering::Relaxed),
                        *entry.key(),
                        Arc::clone(&entry.entity),
                    ));
                }
            }
        }
        // Keep the registry order, including entities spanning several cells.
        hits.sort_unstable_by_key(|&(order, _, _)| order);
        hits.dedup_by_key(|&mut (_, entity_id, _)| entity_id);
        hits.into_iter().map(|(_, _, entity)| entity).collect()
    }

    fn with_players<T>(
        &self,
        registry: &Arc<PlayerRegistry>,
        query: impl FnOnce(&PlayerIndex) -> T,
    ) -> T {
        let index = self
            .players
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if index.matches(registry) {
            return query(&index);
        }
        drop(index);
        let mut index = self
            .players
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !index.matches(registry) {
            index.rebuild(registry);
        }
        query(&index)
    }

    pub fn query(
        &self,
        entities: &ArcSwap<Registry>,
        area: BoundingBox,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<> {
        self.ensure_synced(entities);
        let matched = self.intersecting_entities(&area, |_| true);
        let parts: Vec<_> = if self.has_parts.load(Ordering::Acquire) {
            self.parts
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .filter_map(|(_, weak)| Weak::upgrade(weak))
                .filter(|part| part.get_entity().bounding_box.load().intersects(&area))
                .collect()
        } else {
            Vec::new()
        };
        matched.into_iter().chain(parts)
    }

    pub(super) fn part_by_id(
        &self,
        entities: &ArcSwap<Registry>,
        id: i32,
    ) -> Option<Arc<dyn EntityBase>> {
        self.ensure_synced(entities);
        if !self.has_parts.load(Ordering::Acquire) {
            return None;
        }
        self.parts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(_, weak)| Weak::upgrade(weak))
            .find(|part| part.get_entity().entity_id == id)
    }

    /// Like [`Self::query`], limited to entity types that pass `matches`.
    pub fn query_types<F: Fn(&'static EntityType) -> bool>(
        &self,
        entities: &ArcSwap<Registry>,
        area: BoundingBox,
        matches: F,
    ) -> impl Iterator<Item = Arc<dyn EntityBase>> + use<F> {
        self.ensure_synced(entities);
        self.intersecting_entities(&area, matches).into_iter()
    }

    pub fn query_players(
        &self,
        registry: Arc<PlayerRegistry>,
        area: BoundingBox,
    ) -> impl Iterator<Item = Arc<Player>> + use<> {
        let slots = self.with_players(&registry, |index| {
            let mut slots = index.candidates(&area);
            slots.retain(|&slot| index.intersects(slot, &area));
            slots
        });
        slots.into_iter().map(move |slot| registry[slot].clone())
    }

    pub fn by_id(&self, entities: &ArcSwap<Registry>, id: i32) -> Option<Arc<dyn EntityBase>> {
        self.ensure_synced(entities);
        self.entries.get(&id).map(|e| Arc::clone(&e.entity))
    }

    /// The first entity with `uuid` in registry order, without a scan.
    pub fn by_uuid(&self, entities: &ArcSwap<Registry>, uuid: Uuid) -> Option<Arc<dyn EntityBase>> {
        self.ensure_synced(entities);
        let id = *self.uuids.get(&uuid)?;
        self.entries.get(&id).map(|e| Arc::clone(&e.entity))
    }

    pub fn player_by_id(&self, registry: &Arc<PlayerRegistry>, id: i32) -> Option<Arc<Player>> {
        let slot = self.with_players(registry, |index| index.slots.get(&id).copied())?;
        Some(registry[slot].clone())
    }

    pub fn player_by_uuid(
        &self,
        registry: &Arc<PlayerRegistry>,
        uuid: Uuid,
    ) -> Option<Arc<Player>> {
        let slot = self.with_players(registry, |index| index.uuids.get(&uuid).copied())?;
        Some(registry[slot].clone())
    }

    pub fn for_each_mob(
        &self,
        entities: &ArcSwap<Registry>,
        mut f: impl FnMut(&Arc<dyn EntityBase>),
    ) {
        self.ensure_synced(entities);
        if !self.has_mobs.load(Ordering::Acquire) {
            return;
        }
        let mobs = self
            .mobs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, mob) in mobs.iter() {
            f(mob);
        }
    }

    pub fn set_bounds(&self, entity_id: i32, bounds: &AtomicCell<BoundingBox>, area: BoundingBox) {
        bounds.store(area);
        let next = Self::entity_range(&area);
        let prev = {
            let Some(entry) = self.entries.get(&entity_id) else {
                return;
            };
            entry.bounds.store(area);
            let prev = entry.range.load();
            if prev == next {
                return;
            }
            entry.range.swap(next)
        };
        if prev != next {
            if let (Some(prev_range), Some(next_range)) = (prev, next) {
                for cell in prev_range.cells() {
                    if !next_range.contains(cell) {
                        self.remove_from_cell(entity_id, cell);
                    }
                }
                for cell in next_range.cells() {
                    if !prev_range.contains(cell) {
                        self.cells.entry(cell).or_default().push(entity_id);
                    }
                }
            } else {
                self.remove_from_cells(entity_id, prev);
                self.insert_into_cells(entity_id, next);
            }
        }
    }

    pub fn set_player_bounds(
        &self,
        entity_id: i32,
        bounds: &AtomicCell<BoundingBox>,
        area: BoundingBox,
    ) {
        let index = self
            .players
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Self::entity_range(&area);
        match index.slots.get(&entity_id) {
            None => {
                bounds.store(area);
                return;
            }
            Some(&slot) if index.ranges[slot] == next => {
                index.bounds[slot].store(area);
                bounds.store(area);
                return;
            }
            Some(_) => {}
        }
        drop(index);
        let mut index = self
            .players
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        index.update(entity_id, &area);
        bounds.store(area);
    }
}
