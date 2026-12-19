//! Simulated's navigation table: a plate that holds a navigation target item
//! and gives the sides around its face a redstone signal by how far each side
//! points at the target.
//!
//! The target items are a compass, a recovery compass, a filled map and a
//! redstone magnet. The table is placed on the face it is clicked on and
//! points that way; the item swaps with what the player holds, and an empty
//! hand takes it back. Every tick the table finds its target, tells its
//! neighbours whose signal changed, and sends the angle its arrow shows to
//! the clients.
//! Ported from `S:content.blocks.nav_table` and `S:content.navigation_targets`
//! (Create: Aeronautics' Simulated, MIT licensed) on Create's
//! `DirectionalBlock`. `S:` is `dev.simulated_team.simulated`.

use std::any::Any;
use std::sync::{Arc, Mutex, OnceLock};

use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetRedstonePowerArgs, OnPlaceArgs,
    UseWithItemArgs,
};
use crate::entity::player::{DeathLocation, Player};
use crate::mods::create::decoration::{direction_name, facing_of, set_props};
use crate::mods::create::wrench;
use crate::world::World;
use crate::world::sublevel::rotate;

/// The block entity type, as the clients name it.
pub const ENTITY: &str = "simulated:navigation_table";

/// `SimDataComponents.COMPASS_PLACER`: who put the recovery compass in.
pub const COMPASS_PLACER: &str = "simulated:compass_placer";
/// `SimDataComponents.LAST_PLAYER_DEATH_LOCATION`: where that player last
/// died, for while they are offline.
pub const LAST_DEATH_LOCATION: &str = "simulated:last_player_death_location";

/// `NavigationTarget.getDeadzone`: closer than this to the table, a target
/// gives no signal.
const DEADZONE: f64 = 2.0;

/// `NavigationTarget.calculateSideStrength`: the factor of the angle.
const STRENGTH_PER_PI: f64 = 30.0;

/// `SimNavigationTargets`: the navigation target each item is, by the item's
/// registry name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Compass,
    RecoveryCompass,
    Map,
    Magnet,
}

impl Target {
    /// `NavigationTarget.ofStack`: the item's target, `None` for any other.
    fn of(stack: &ItemStack) -> Option<Self> {
        match stack.item.registry_key {
            "compass" => Some(Self::Compass),
            "recovery_compass" => Some(Self::RecoveryCompass),
            "filled_map" => Some(Self::Map),
            "simulated:redstone_magnet" => Some(Self::Magnet),
            _ => None,
        }
    }

    /// `getMaxRange`: the furthest a target still counts; none for zero.
    const MAX_RANGE: f64 = 0.0;

    /// `getTarget`: where the held item points, in the world.
    fn target(
        self,
        world: &Arc<World>,
        entity: &NavTableBlockEntity,
        stack: &ItemStack,
    ) -> Option<Vector3<f64>> {
        match self {
            // `level.getSharedSpawnPos().getCenter()`; the lodestone tracker
            // is not kept.
            Self::Compass => {
                let info = world.level_info.load();
                Some(Vector3::new(
                    f64::from(info.spawn_x) + 0.5,
                    f64::from(info.spawn_y) + 0.5,
                    f64::from(info.spawn_z) + 0.5,
                ))
            }
            Self::RecoveryCompass => recovery_target(world, stack),
            // `MapNavigationTarget`: the nearest findable decoration of the
            // map, which Pumpkin's item stacks do not keep.
            Self::Map => None,
            // Ten blocks north of the table, as a test target.
            Self::Magnet => Some(entity.projected_self_pos(world) + Vector3::new(0.0, 0.0, -10.0)),
        }
    }

    /// `onInsert`: the recovery compass remembers who put it in, and where
    /// they last died.
    fn on_insert(self, stack: &mut ItemStack, player: Option<&Player>) {
        if self != Self::RecoveryCompass {
            return;
        }
        let (Some(player), Some(type_id)) = (player, component_type(COMPASS_PLACER)) else {
            return;
        };
        stack.set_modded_component(
            type_id,
            NbtTag::IntArray(uuid_words(player.gameprofile.id.as_u128())),
        );
        if let Some(death) = player
            .last_death_location
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && let Some(type_id) = component_type(LAST_DEATH_LOCATION)
        {
            stack.set_modded_component(type_id, death_tag(death));
        }
    }

    /// `onExtract`: the recovery compass forgets both.
    fn on_extract(self, stack: &mut ItemStack) {
        if self != Self::RecoveryCompass {
            return;
        }
        for name in [COMPASS_PLACER, LAST_DEATH_LOCATION] {
            if let Some(type_id) = component_type(name) {
                stack.remove_modded_component(type_id);
            }
        }
    }
}

/// `RecoveryCompassNavigationTarget.getTarget`: who put the compass in
/// tells where they last died, if in the table's level; while they are away,
/// the compass remembers.
fn recovery_target(world: &Arc<World>, stack: &ItemStack) -> Option<Vector3<f64>> {
    let placer = placer_of(stack)?;
    let location = world.get_player_by_uuid(placer).map_or_else(
        || death_location_of(stack),
        |player| {
            player
                .last_death_location
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        },
    )?;
    (location.dimension == world.dimension.minecraft_name)
        .then(|| location.position.to_centered_f64())
}

/// The client's registry id of the data component type `name`.
fn component_type(name: &str) -> Option<u16> {
    static TYPES: OnceLock<Vec<(&'static str, u16)>> = OnceLock::new();
    TYPES
        .get_or_init(|| {
            [COMPASS_PLACER, LAST_DEATH_LOCATION]
                .into_iter()
                .filter_map(|name| mods::data_component_type_id(name).map(|id| (name, id)))
                .collect()
        })
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, id)| *id)
}

/// `UUIDUtil.CODEC`: the UUID's four ints, most significant first.
fn uuid_words(bits: u128) -> Vec<i32> {
    (0..4)
        .map(|index| (bits >> (96 - 32 * index)) as i32)
        .collect()
}

fn placer_of(stack: &ItemStack) -> Option<uuid::Uuid> {
    let type_id = component_type(COMPASS_PLACER)?;
    let NbtTag::IntArray(words) = stack.get_modded_component(type_id)? else {
        return None;
    };
    let [a, b, c, d] = words[..] else {
        return None;
    };
    let bits = [a, b, c, d]
        .into_iter()
        .enumerate()
        .fold(0u128, |bits, (index, word)| {
            bits | (u128::from(word as u32) << (96 - 32 * index))
        });
    Some(uuid::Uuid::from_u128(bits))
}

/// `GlobalPos.CODEC`: `{ dim, pos }`.
fn death_tag(death: &DeathLocation) -> NbtTag {
    let mut tag = NbtCompound::new();
    tag.put_string("dim", death.dimension.clone());
    tag.put(
        "pos",
        NbtTag::IntArray(vec![
            death.position.0.x,
            death.position.0.y,
            death.position.0.z,
        ]),
    );
    NbtTag::Compound(tag)
}

/// `readCurrentTarget`: `CurrentTarget` as a list of three doubles.
fn current_target_of(nbt: &NbtCompound) -> Option<Vector3<f64>> {
    let NbtTag::List(parts) = nbt.get("CurrentTarget")? else {
        return None;
    };
    let [NbtTag::Double(x), NbtTag::Double(y), NbtTag::Double(z)] = parts.as_slice() else {
        return None;
    };
    Some(Vector3::new(*x, *y, *z))
}

fn death_location_of(stack: &ItemStack) -> Option<DeathLocation> {
    let type_id = component_type(LAST_DEATH_LOCATION)?;
    let NbtTag::Compound(tag) = stack.get_modded_component(type_id)? else {
        return None;
    };
    let coords = tag.get_int_array("pos")?;
    let [x, y, z] = coords[..] else {
        return None;
    };
    Some(DeathLocation {
        dimension: tag.get_string("dim")?.to_owned(),
        position: BlockPos(Vector3::new(x, y, z)),
    })
}

/// What the table remembers: the item in it, where that item points, the
/// angle its arrow shows, and the signal each of its sides last gave.
struct NavData {
    held: ItemStack,
    target: Option<Vector3<f64>>,
    relative_angle: f32,
    strengths: [i32; 6],
}

/// Simulated's `NavTableBlockEntity`.
pub struct NavTableBlockEntity {
    position: BlockPos,
    data: Mutex<NavData>,
}

impl NavTableBlockEntity {
    /// A fresh table at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(NavData {
                held: ItemStack::EMPTY.clone(),
                target: None,
                relative_angle: 0.0,
                strengths: [-1; 6],
            }),
        }
    }

    /// `read`.
    pub(in crate::mods::simulated) fn read(nbt: &NbtCompound, position: BlockPos) -> Self {
        Self {
            position,
            data: Mutex::new(NavData {
                held: nbt
                    .get_compound("CurrentStack")
                    .and_then(ItemStack::read_item_stack)
                    .unwrap_or_else(|| ItemStack::EMPTY.clone()),
                target: current_target_of(nbt),
                relative_angle: nbt.get_float("RelativeAngle").unwrap_or(0.0),
                strengths: [-1; 6],
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, NavData> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getProjectedSelfPos`: the middle of the table as Sable shows it.
    fn projected_self_pos(&self, world: &World) -> Vector3<f64> {
        world.shown_position(&self.position)
    }

    /// `updateTarget`.
    fn update_target(&self, world: &Arc<World>) -> bool {
        let held = self.lock().held.clone();
        let target = Target::of(&held).and_then(|target| target.target(world, self, &held));
        let mut data = self.lock();
        if data.target == target {
            return false;
        }
        data.target = target;
        true
    }

    /// `updateCurrentAngle`: the angle to the target round the table's face,
    /// counterclockwise from east, for the arrow the client draws.
    fn update_angle(&self, world: &Arc<World>) -> bool {
        let Some(target) = self.lock().target else {
            let mut data = self.lock();
            let changed = data.relative_angle != 0.0;
            data.relative_angle = 0.0;
            return changed;
        };
        let Some(facing) = facing_of(world.get_block_state_id(&self.position)) else {
            return false;
        };
        let mut direction = target.sub(&self.projected_self_pos(world));
        if direction.length() < 1.0e-6 {
            direction = Vector3::new(0.0, 0.0, 0.0);
        } else {
            direction = direction * (1.0 / direction.length());
        }
        // Into the sub-level's frame, then turned so the face points up.
        if let Some(orientation) = world.sublevel_orientation_at(&self.position) {
            direction = rotate(conjugate(orientation), direction);
        }
        // `rotateQuat` turns a vector by the other way round.
        direction = rotate(conjugate(facing.get_rotation()), direction);
        let angle = (direction.z.atan2(direction.x))
            .to_degrees()
            .rem_euclid(360.0);
        let mut data = self.lock();
        let changed = (data.relative_angle - angle as f32).abs() > 1.0e-3;
        data.relative_angle = angle as f32;
        changed
    }

    /// `getRedstoneStrength`: `calculateSideStrength` of the held target, for
    /// the reader on the table's `direction` side.
    fn redstone_strength(&self, world: &World, direction: BlockDirection) -> i32 {
        let target = {
            let data = self.lock();
            if Target::of(&data.held).is_none() {
                return 0;
            }
            let Some(at) = data.target else {
                return 0;
            };
            at
        };
        let Some(facing) = facing_of(world.get_block_state_id(&self.position)) else {
            return 0;
        };
        let normal = facing.to_offset().to_f64();
        let mut difference = target.sub(&self.projected_self_pos(world));
        if let Some(orientation) = world.sublevel_orientation_at(&self.position) {
            difference = rotate(conjugate(orientation), difference);
        }
        // `getPlaneProjectedPos`: onto the plane of the face.
        let projected = difference.sub(&(normal * difference.dot(&normal)));
        let distance = projected.length();
        if (Target::MAX_RANGE > 0.0 && distance > Target::MAX_RANGE - 1.0e-4)
            || distance < DEADZONE - 1.0e-4
        {
            return 0;
        }
        let side = direction.to_offset().to_f64();
        let dot = -projected.dot(&side) / distance;
        (dot.asin() / std::f64::consts::PI * STRENGTH_PER_PI + 0.5) as i32
    }

    /// `selectivelyUpdateNeighbors`: the neighbours whose side's signal
    /// changed are told; whether any did.
    fn update_neighbours(&self, world: &Arc<World>) -> bool {
        let state = world.get_block_state_id(&self.position);
        let Some(facing) = facing_of(state) else {
            return false;
        };
        let block = Block::from_state_id(state);
        let mut changed = false;
        for direction in BlockDirection::all() {
            if direction.to_axis() == facing.to_axis() {
                continue;
            }
            let strength = self.redstone_strength(world.as_ref(), direction);
            let index = direction.to_index() as usize;
            let mut data = self.lock();
            if data.strengths[index] == strength {
                continue;
            }
            data.strengths[index] = strength;
            drop(data);
            changed = true;
            world.update_neighbor(&self.position.offset(direction.to_offset()), block);
        }
        changed
    }

    /// `switchStacks`: the held item goes in, and the one in comes back to
    /// the player's inventory.
    fn switch_stacks(
        &self,
        world: &Arc<World>,
        player: &Player,
        held: &mut ItemStack,
    ) -> BlockActionResult {
        let new_target = Target::of(held);
        if !held.is_empty() && new_target.is_none() {
            return BlockActionResult::PassToDefaultBlockAction;
        }
        let mut insert = held.clone();
        insert.item_count = 1;
        let mut extracted = {
            let mut data = self.lock();
            std::mem::replace(&mut data.held, insert.clone())
        };
        if let Some(old_target) = Target::of(&extracted) {
            old_target.on_extract(&mut extracted);
        }
        if let Some(new_target) = new_target {
            new_target.on_insert(&mut insert, Some(player));
        }
        self.lock().held = insert.clone();
        if player.gamemode.load() != pumpkin_util::GameMode::Creative {
            held.decrement(1);
        }
        // Inserted, picked up, or changed.
        let sound = if extracted.is_empty() {
            Sound::EntityItemFrameAddItem
        } else if insert.is_empty() {
            Sound::EntityItemPickup
        } else {
            Sound::EntityItemFrameAddItem
        };
        if !extracted.is_empty() {
            offer_or_drop_stack(player, extracted);
        }
        let pitch = 0.8 + rand::random::<f32>() * 0.4;
        world.play_sound_fine(
            sound,
            SoundCategory::Players,
            &self.position.to_centered_f64(),
            0.75,
            pitch,
        );
        BlockActionResult::SuccessServer
    }

    /// `dropHeldItem`.
    fn drop_held_item(&self, world: &Arc<World>) {
        let mut held = std::mem::replace(&mut self.lock().held, ItemStack::EMPTY.clone());
        if held.is_empty() {
            return;
        }
        if let Some(target) = Target::of(&held) {
            target.on_extract(&mut held);
        }
        let _ = world.drop_stack_at(self.position.to_centered_f64(), Vector3::default(), held);
    }

    /// `sendData`: the client draws the arrow by the NBT.
    fn sync(&self, world: &Arc<World>) {
        if let Some(entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&entity);
        }
    }

    fn tick(&self, world: &Arc<World>) {
        let target_changed = self.update_target(world);
        let angle_changed = self.update_angle(world);
        if self.update_neighbours(world) {
            world.update_neighbors(&self.position, None);
        }
        // Vanilla sends every tick; the client only needs the news when
        // something moved.
        if target_changed || angle_changed {
            self.sync(world);
        }
    }
}

/// `Direction.getRotation`: the turn that takes up to `direction`, as JOML
/// composes `rotationXYZ` (about X, then Y, then Z).
trait FacingRotation: Copy {
    fn get_rotation(self) -> [f32; 4];
}

impl FacingRotation for BlockDirection {
    fn get_rotation(self) -> [f32; 4] {
        use std::f32::consts::{FRAC_PI_2, PI};
        let half = |angle: f32| (angle * 0.5).sin_cos();
        let about_x = |angle: f32| {
            let (sin, cos) = half(angle);
            [sin, 0.0, 0.0, cos]
        };
        let about_z = |angle: f32| {
            let (sin, cos) = half(angle);
            [0.0, 0.0, sin, cos]
        };
        match self {
            Self::Down => about_x(PI),
            Self::Up => [0.0, 0.0, 0.0, 1.0],
            Self::South => about_x(FRAC_PI_2),
            // `rotationXYZ(π/2, 0, π)` and `rotationXYZ(π/2, 0, ±π/2)`:
            // X times Z.
            Self::North => hamilton(about_x(FRAC_PI_2), about_z(PI)),
            Self::West => hamilton(about_x(FRAC_PI_2), about_z(FRAC_PI_2)),
            Self::East => hamilton(about_x(FRAC_PI_2), about_z(-FRAC_PI_2)),
        }
    }
}

/// The Hamilton product `a * b`, both `(x, y, z, w)`.
fn hamilton(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn conjugate(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

impl BlockEntity for NavTableBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    /// `write`.
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let data = self.lock();
        let mut held = NbtCompound::new();
        if !data.held.is_empty() {
            data.held.write_item_stack(&mut held);
        }
        nbt.put_compound("CurrentStack", held);
        if let Some(target) = data.target {
            nbt.put_list(
                "CurrentTarget",
                vec![
                    NbtTag::Double(target.x),
                    NbtTag::Double(target.y),
                    NbtTag::Double(target.z),
                ],
            );
        }
        nbt.put_float("RelativeAngle", data.relative_angle);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        Self::read(nbt, position)
    }

    fn resource_location(&self) -> &'static str {
        ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `sendData`: the client draws the arrow by what the table remembers.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    /// `onRemove`.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.drop_held_item(world);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Simulated's `NavTableBlock`.
pub struct NavTableBlock;

impl BlockMetadata for NavTableBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[ENTITY])
    }
}

impl BlockBehaviour for NavTableBlock {
    /// `getStateForPlacement`: the table faces the way it was clicked on.
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let facing = args.use_item_on.face.0;
        let facing = BlockDirection::try_from(facing).unwrap_or(BlockDirection::Up);
        set_props(
            args.block,
            args.block.default_state.id,
            &[("facing", direction_name(facing))],
        )
    }

    /// `useItemOn`: a target item or an empty hand swaps the held stack with
    /// the table's; a wrench turns it.
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        if wrench::is_wrench(args.item_stack) {
            return wrench::use_on(&args);
        }
        let Some(table) = nav_table_at(args.world, args.position) else {
            return BlockActionResult::PassToDefaultBlockAction;
        };
        table.switch_stacks(args.world, args.player, args.item_stack)
    }

    /// `canConnectRedstone`: every axis but the one it faces along.
    fn emits_redstone_power(&self, args: EmitsRedstonePowerArgs<'_>) -> bool {
        facing_of(args.state.id).is_some_and(|facing| facing.to_axis() != args.direction.to_axis())
    }

    /// `getSignal`: nothing along its face's axis, else by the side.
    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        let Some(facing) = facing_of(args.state.id) else {
            return 0;
        };
        if facing.to_axis() == args.direction.to_axis() {
            return 0;
        }
        let Some(table) = nav_table_at(args.world, args.position) else {
            return 0;
        };
        table
            .redstone_strength(args.world, args.direction)
            .clamp(0, 15) as u8
    }

    /// `getDirectSignal`: a table on a wall powers the block under it.
    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        if facing_of(args.state.id)
            .is_some_and(|facing| facing.to_axis() != BlockDirection::Up.to_axis())
            && args.direction == BlockDirection::Down
        {
            return self.get_weak_redstone_power(args);
        }
        0
    }

    /// `commonCheckWeakPower`.
    fn should_check_weak_power(&self, _state: &pumpkin_data::BlockState) -> bool {
        false
    }
}

fn nav_table_at(world: &World, position: &BlockPos) -> Option<Arc<NavTableBlockEntity>> {
    crate::mods::create::logistics::inventory::downcast_block_entity(
        &world.get_block_entity(position)?,
    )
}

/// Registers how the recovery compass's components travel.
pub(crate) fn register_components() {
    use pumpkin_protocol::codec::modded_component::{
        ModdedComponentCodec, register_modded_component,
    };
    register_modded_component(COMPASS_PLACER, ModdedComponentCodec::Uuid);
    register_modded_component(LAST_DEATH_LOCATION, ModdedComponentCodec::GlobalPos);
}
