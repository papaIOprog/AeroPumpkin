//! Simulated's ropes: a strand of rope that a coupling item ties between
//! two holders, a rope connector or a rope winch, in the world or on
//! crafts; the winch winds it in and out as it turns.
//!
//! The owner of a strand, the winch of the two or else the first holder
//! clicked, keeps it; the physics of its points is `pumpkin_sublevel`'s,
//! fed every tick from what the holders remember (`World::rope_tick`),
//! and the points come back to the clients as Simulated's rope packets,
//! which draw the rope and slide players along it themselves. `S:` is
//! `dev.simulated_team.simulated.content.blocks.rope`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId, mods};
use pumpkin_inventory::screen_handler::offer_or_drop_stack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::modded_component::{ModdedComponentCodec, register_modded_component};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use uuid::Uuid;

use crate::block::entities::BlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{BlockBehaviour, BlockMetadata, OnPlaceArgs, PlacedArgs, UseWithItemArgs};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::item::{ItemBehaviour, ItemMetadata};
use crate::mods::create::kinetics::{self, KineticCell, KineticData, KineticEntity};
use crate::mods::create::wrench;
use crate::mods::glue::play_named_sound;
use crate::mods::simulated::directional_axis::{facing, placed};
use crate::server::Server;
use crate::world::World;

/// The block entity types, as the clients name them.
pub const CONNECTOR_ENTITY: &str = "simulated:rope_connector";
pub const WINCH_ENTITY: &str = "simulated:rope_winch";
const CONNECTOR_BLOCK: &str = "simulated:rope_connector";
const WINCH_BLOCK: &str = "simulated:rope_winch";
/// The coupling item, and the rope's own block, whose chips fly off it.
const COUPLING_ITEM: &str = "simulated:rope_coupling";
const ROPE_BLOCK: &str = "simulated:rope";
/// `SimDataComponents.ROPE_FIRST_CONNECTION`: the first holder the
/// coupling was used on.
const FIRST_CONNECTION: &str = "simulated:rope_first_connection";
/// `SimTags.Items.DESTROYS_ROPE`: shears.
const DESTROYS_ROPE: &str = "simulated:destroys_rope";
/// `SimSoundEvents.ROPE_WINCH_STRETCH`.
const STRETCH_SOUND: &str = "simulated:block.rope_winch.stretch";

/// `S:ClientboundRopeDataPacket`, `S:ClientboundRopeStoppedPacket`,
/// `S:RopeRidingPacket` and `S:RopeBreakPacket`.
pub const ROPE_DATA: &str = "simulated:rope_data";
pub const ROPE_STOPPED: &str = "simulated:rope_stopped";
pub const RIDE_ROPE: &str = "simulated:ride_rope";
pub const BREAK_ROPE: &str = "simulated:break_rope";

/// `SimBlockConfigs.maxRopeRange`: how far apart two holders may be, and
/// the longest a winch lets a rope reach.
pub const MAX_ROPE_RANGE: f64 = 40.0;
/// `SimBlockConfigs.maxRopeStretchAllowed`, in hundredths.
const MAX_ROPE_STRETCH: f64 = 0.25;
/// `ServerRopeStrand.SEGMENT_LENGTH`.
const SEGMENT_LENGTH: f64 = 1.0;
/// `ServerRopeStrand.needsSync`: a point moved a tenth of a sixteenth.
const SYNC_THRESHOLD: f64 = 1.0 / 160.0;
/// `RopeWinchBlockEntity.updateRopeStrandExtension`: the least points a
/// strand keeps as a winch winds in.
const MIN_POINTS: usize = 2;
/// `getMovementSpeed`: how far a winch moves its rope in a tick, at most.
const MAX_MOVEMENT: f32 = 0.49;

/// How many holders are loaded; none means the tick has nothing to do.
static LOADED: AtomicUsize = AtomicUsize::new(0);

/// Whether any rope holder is loaded.
#[must_use]
pub fn any_loaded() -> bool {
    LOADED.load(Ordering::Relaxed) > 0
}

/// Whether `block` is one of the two holders, the connector or the winch.
#[must_use]
pub fn is_holder(block: &Block) -> bool {
    matches!(block.name, CONNECTOR_BLOCK | WINCH_BLOCK)
}

/// `RopeAttachmentPoint`: which end of a strand an attachment holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RopeAttachmentPoint {
    Start,
    End,
}

impl RopeAttachmentPoint {
    const fn name(self) -> &'static str {
        match self {
            Self::Start => "START",
            Self::End => "END",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "START" => Some(Self::Start),
            "END" => Some(Self::End),
            _ => None,
        }
    }
}

/// `RopeAttachment`: the holder of one end, and the craft it stood on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RopeAttachment {
    pub point: RopeAttachmentPoint,
    pub sub_level: Option<Uuid>,
    pub block: BlockPos,
}

/// `ServerRopeStrand` as its owner keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Strand {
    pub id: Uuid,
    /// In the world, from the start holder to the end.
    pub points: Vec<[f64; 3]>,
    pub start: RopeAttachment,
    pub end: RopeAttachment,
    /// `extensionGoal`: how far the first segment, the winch's, reaches.
    pub extension_goal: f64,
    /// `lastNetworkedPoints`, `networkingStopped` and `trackingPlayers`.
    pub(crate) networked: Vec<[f64; 3]>,
    pub(crate) stopped: bool,
    pub(crate) tracking: Vec<Uuid>,
}

impl Strand {
    /// `getCurrentExtension`: the points' reach end to end.
    #[must_use]
    pub fn current_extension(&self) -> f64 {
        self.points
            .windows(2)
            .map(|pair| {
                Vector3::new(
                    pair[1][0] - pair[0][0],
                    pair[1][1] - pair[0][1],
                    pair[1][2] - pair[0][2],
                )
                .length()
            })
            .sum()
    }

    /// `needsSync`: a point came or went, or moved a tenth of a sixteenth.
    #[must_use]
    pub fn needs_sync(&self) -> bool {
        self.networked.len() != self.points.len()
            || self
                .points
                .iter()
                .zip(&self.networked)
                .any(|(now, before)| {
                    Vector3::new(now[0] - before[0], now[1] - before[1], now[2] - before[2])
                        .length_squared()
                        > SYNC_THRESHOLD * SYNC_THRESHOLD
                })
    }

    /// `justSynced`.
    pub fn just_synced(&mut self) {
        self.networked.clone_from(&self.points);
    }
}

/// `RopeStrandHolderBehavior`, shared by the two holders.
pub struct RopeHolder {
    /// `strandOwner`.
    owner: AtomicBool,
    /// `attachedRopeID`.
    attached: Mutex<Option<Uuid>>,
    /// `ownedServerStrand`.
    strand: Mutex<Option<Strand>>,
}

impl Default for RopeHolder {
    fn default() -> Self {
        LOADED.fetch_add(1, Ordering::Relaxed);
        Self {
            owner: AtomicBool::new(false),
            attached: Mutex::new(None),
            strand: Mutex::new(None),
        }
    }
}

impl Drop for RopeHolder {
    fn drop(&mut self) {
        LOADED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl RopeHolder {
    fn attached(&self) -> Option<Uuid> {
        *self
            .attached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getOwnedStrand`.
    #[must_use]
    pub fn strand(&self) -> Option<Strand> {
        self.strand
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// `takeOwnedStrand`, and what the physics gives back.
    pub(crate) fn set_strand(&self, strand: Option<Strand>) {
        *self
            .strand
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = strand;
    }

    /// `ownsRope`.
    #[must_use]
    pub fn owns_rope(&self) -> bool {
        self.owner.load(Ordering::Relaxed)
    }

    /// `isAttached`.
    #[must_use]
    pub fn is_attached(&self) -> bool {
        self.attached().is_some()
    }

    /// `detachRope`: the holder forgets the strand it was attached to.
    fn detach(&self) {
        self.owner.store(false, Ordering::Relaxed);
        *self
            .attached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.set_strand(None);
    }

    /// `write`: whether it owns the strand, the strand's id, and the
    /// strand itself, which client packets leave out.
    fn write(&self, nbt: &mut NbtCompound, client_packet: bool) {
        nbt.put_bool("OwnStrand", self.owns_rope());
        if let Some(id) = self.attached() {
            nbt.put_uuid("HasRopeAttached", id);
        }
        if !client_packet && let Some(strand) = self.strand() {
            nbt.put_compound("Strand", strand_tag(&strand));
        }
    }

    /// `read`.
    fn read(&self, nbt: &NbtCompound) {
        self.owner.store(
            nbt.get_bool("OwnStrand").unwrap_or(false),
            Ordering::Relaxed,
        );
        *self
            .attached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt.get_uuid("HasRopeAttached");
        if let Some(tag) = nbt.get_compound("Strand")
            && let Some(strand) = read_strand(tag)
        {
            self.set_strand(Some(strand));
        }
    }
}

/// `ServerRopeStrand.CODEC`: the id as a string, the points as lists of
/// three doubles, the attachments, and the extension goal.
fn strand_tag(strand: &Strand) -> NbtCompound {
    let mut tag = NbtCompound::new();
    tag.put_string("uuid", strand.id.to_string());
    tag.put_list(
        "points",
        strand
            .points
            .iter()
            .map(|point| {
                NbtTag::List(vec![
                    NbtTag::Double(point[0]),
                    NbtTag::Double(point[1]),
                    NbtTag::Double(point[2]),
                ])
            })
            .collect(),
    );
    tag.put_list(
        "attachments",
        [&strand.start, &strand.end]
            .into_iter()
            .map(|attachment| {
                let mut tag = NbtCompound::new();
                tag.put_string("point", attachment.point.name().to_owned());
                if let Some(sub_level) = attachment.sub_level {
                    tag.put_string("subLevelID", sub_level.to_string());
                }
                tag.put(
                    "blockAttachment",
                    NbtTag::IntArray(vec![
                        attachment.block.0.x,
                        attachment.block.0.y,
                        attachment.block.0.z,
                    ]),
                );
                NbtTag::Compound(tag)
            })
            .collect(),
    );
    tag.put_double("extension_goal", strand.extension_goal);
    tag
}

fn read_strand(tag: &NbtCompound) -> Option<Strand> {
    let id = Uuid::parse_str(tag.get_string("uuid")?).ok()?;
    let mut points = Vec::new();
    for point in tag.get_list("points")? {
        let NbtTag::List(coords) = point else {
            return None;
        };
        let [NbtTag::Double(x), NbtTag::Double(y), NbtTag::Double(z)] = coords.as_slice() else {
            return None;
        };
        points.push([*x, *y, *z]);
    }
    let mut attachments = [None, None];
    for attachment in tag.get_list("attachments")? {
        let NbtTag::Compound(attachment) = attachment else {
            return None;
        };
        let point = RopeAttachmentPoint::from_name(attachment.get_string("point")?)?;
        let sub_level = attachment
            .get_string("subLevelID")
            .and_then(|id| Uuid::parse_str(id).ok());
        let block = attachment.get_int_array("blockAttachment")?;
        let [x, y, z] = block else {
            return None;
        };
        attachments[usize::from(point == RopeAttachmentPoint::End)] = Some(RopeAttachment {
            point,
            sub_level,
            block: BlockPos::new(*x, *y, *z),
        });
    }
    let [Some(start), Some(end)] = attachments else {
        return None;
    };
    Some(Strand {
        id,
        points,
        start,
        end,
        extension_goal: tag.get_double("extension_goal")?,
        networked: Vec::new(),
        stopped: false,
        tracking: Vec::new(),
    })
}

/// A block entity that holds a rope end: the connector or the winch.
#[derive(Clone)]
pub enum Holder {
    Connector(Arc<RopeConnectorBlockEntity>),
    Winch(Arc<RopeWinchBlockEntity>),
}

impl Holder {
    /// `RopeItem.getRopeHolder`: the holder at `block`, if any.
    #[must_use]
    pub fn at(world: &World, block: &BlockPos) -> Option<Self> {
        Self::of(&world.get_block_entity(block)?)
    }

    /// The holder behind `entity`, if it is one.
    #[must_use]
    pub(crate) fn of(entity: &Arc<dyn BlockEntity>) -> Option<Self> {
        if let Some(connector) = RopeConnectorBlockEntity::own(entity) {
            return Some(Self::Connector(connector));
        }
        RopeWinchBlockEntity::own(entity).map(Self::Winch)
    }

    /// The behaviour the holder keeps its rope by.
    #[must_use]
    pub(crate) fn holder(&self) -> &RopeHolder {
        match self {
            Self::Connector(connector) => &connector.holder,
            Self::Winch(winch) => &winch.holder,
        }
    }

    /// Where the holder stands, in its own level.
    #[must_use]
    pub fn position(&self) -> BlockPos {
        match self {
            Self::Connector(connector) => connector.position,
            Self::Winch(winch) => winch.position,
        }
    }

    /// Whether this is the winch.
    #[must_use]
    pub const fn is_winch(&self) -> bool {
        matches!(self, Self::Winch(_))
    }

    /// The holder as the world keeps it.
    #[must_use]
    pub fn entity(&self) -> Arc<dyn BlockEntity> {
        match self {
            Self::Connector(connector) => Arc::clone(connector) as Arc<dyn BlockEntity>,
            Self::Winch(winch) => Arc::clone(winch) as Arc<dyn BlockEntity>,
        }
    }

    /// `getAttachmentPoint`, in the holder's own level: the connector's
    /// three sixteenths back from the way it faces, the winch's its
    /// block's middle.
    #[must_use]
    pub fn attachment_point(&self, world: &World) -> Vector3<f64> {
        let position = self.position();
        match self {
            Self::Connector(_) => {
                let points = facing(world.get_block_state_id(&position))
                    .unwrap_or(BlockDirection::North)
                    .to_offset();
                position.to_centered_f64()
                    - Vector3::new(
                        f64::from(points.x) * (3.0 / 16.0),
                        f64::from(points.y) * (3.0 / 16.0),
                        f64::from(points.z) * (3.0 / 16.0),
                    )
            }
            Self::Winch(_) => position.to_centered_f64(),
        }
    }

    /// `notifyUpdate`: the clients hear what the holder remembers.
    pub fn sync(&self, world: &Arc<World>) {
        world.update_block_entity(&self.entity());
    }
}

/// The strand a holder is attached to, and the owner that keeps it:
/// `getAttachedStrand` through `ServerLevelRopeManager`.
#[must_use]
pub fn attached_strand(world: &World, holder: &RopeHolder) -> Option<(Holder, Strand)> {
    let id = holder.attached()?;
    let owner = Holder::at(world, &world.rope_owner(id)?)?;
    let strand = owner.holder().strand()?;
    (strand.id == id).then_some((owner, strand))
}

/// `GameRules.RULE_DOBLOCKDROPS`.
#[must_use]
pub fn tile_drops(world: &World) -> bool {
    matches!(
        world.get_game_rule(&GameRule::BlockDrops),
        GameRuleValue::Bool(true)
    )
}

/// The coupling item, as the stack that comes back from a rope.
#[must_use]
fn coupling() -> &'static Item {
    Item::from_registry_key(COUPLING_ITEM).unwrap_or(&Item::AIR)
}

/// `RopeStrandHolderBehavior.createRope`: the owner ties a strand to
/// `target`; `false` when the target is taken or too far.
pub fn create_rope(world: &Arc<World>, owner: &Holder, target: &Holder, drop_item: bool) -> bool {
    let (owner_holder, target_holder) = (owner.holder(), target.holder());
    if owner.position() == target.position() || target_holder.is_attached() {
        return false;
    }
    let shown = |holder: &Holder| world.shown_in_world(holder.attachment_point(world));
    let (rope_start, rope_target) = (shown(owner), shown(target));
    let apart = rope_target - rope_start;
    let distance = apart.length();
    if distance > MAX_ROPE_RANGE {
        return false;
    }
    if owner_holder.strand().is_some() {
        destroy_rope(world, owner, None, None, drop_item && tile_drops(world));
    }
    let whole = distance.floor();
    let short = distance - whole;
    let way = apart * (1.0 / distance.max(1.0e-9));
    let mut points = vec![[rope_start.x, rope_start.y, rope_start.z]];
    for i in 0..(whole as usize + 1).max(1) {
        let at = rope_start + way * (i as f64 + short);
        points.push([at.x, at.y, at.z]);
    }
    let strand = Strand {
        id: Uuid::new_v4(),
        points,
        start: RopeAttachment {
            point: RopeAttachmentPoint::Start,
            sub_level: world.sublevel_uuid_at(&owner.position()),
            block: owner.position(),
        },
        end: RopeAttachment {
            point: RopeAttachmentPoint::End,
            sub_level: world.sublevel_uuid_at(&target.position()),
            block: target.position(),
        },
        extension_goal: short,
        networked: Vec::new(),
        stopped: false,
        tracking: Vec::new(),
    };
    owner_holder.owner.store(true, Ordering::Relaxed);
    *owner_holder
        .attached
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(strand.id);
    owner_holder.set_strand(Some(strand.clone()));
    target_holder.owner.store(false, Ordering::Relaxed);
    *target_holder
        .attached
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(strand.id);
    world.rope_strand_added(strand.id, owner.position());
    owner.sync(world);
    target.sync(world);
    true
}

/// `RopeStrandHolderBehavior.destroyRope`: the owner lets its rope go.
///
/// The other holder forgets it, the coupling comes back to `player` or
/// lies at `drop` (the strand's middle without one), and the rope's points
/// sound and crumble as they go.
pub fn destroy_rope(
    world: &Arc<World>,
    owner: &Holder,
    player: Option<&Arc<Player>>,
    drop: Option<Vector3<f64>>,
    return_item: bool,
) {
    let holder = owner.holder();
    if !holder.owns_rope() {
        return;
    }
    if let Some(strand) = holder.strand() {
        if let Some(target) = Holder::at(world, &strand.end.block) {
            target.holder().detach();
            target.sync(world);
        }
        if return_item {
            let stack = ItemStack::new(1, coupling());
            let kept = player.is_some_and(|player| {
                player.is_creative() && player.inventory().contains_item(coupling())
            });
            if let Some(player) = player.filter(|_| !kept) {
                offer_or_drop_stack(player.as_ref(), stack);
            } else if player.is_none() {
                let middle = strand.points[strand.points.len() / 2];
                let at = drop.unwrap_or(Vector3::new(middle[0], middle[1], middle[2]));
                world.drop_stack_at(at, Vector3::new(0.0, 0.0, 0.0), stack);
            }
        }
        let chips = Block::from_registry_key(ROPE_BLOCK).map(|block| block.default_state.id);
        for point in &strand.points {
            let at = Vector3::new(point[0], point[1], point[2]);
            play_named_sound(
                world,
                "minecraft:block.wool.break",
                SoundCategory::Blocks,
                &at,
                0.5,
                1.0,
                None,
            );
            if let Some(chips) = chips {
                world.block_particles(chips, at, 10);
            }
        }
    }
    world.rope_strand_removed(holder.attached());
    holder.detach();
    owner.sync(world);
}

/// `RopeStrandHolderBehavior.destroy`: a holder that goes takes its rope
/// with it, dropping the coupling where it stood unless the game rules
/// keep tile drops, or has the owner do that.
pub fn holder_removed(world: &Arc<World>, holder: &Holder) {
    let drops = tile_drops(world);
    let own = holder.holder();
    if !own.owns_rope()
        && own.is_attached()
        && let Some((owner, _)) = attached_strand(world, own)
    {
        destroy_rope(
            world,
            &owner,
            None,
            Some(holder.attachment_point(world)),
            drops,
        );
        return;
    }
    destroy_rope(
        world,
        holder,
        None,
        Some(holder.attachment_point(world)),
        drops,
    );
}

/// `RopeHolderBlock.shearRope`: an item of `#simulated:destroys_rope` on a
/// holder with a rope cuts it at its owner; `false` when there is none.
pub fn shear_rope(world: &Arc<World>, holder: &Holder, player: &Arc<Player>) -> bool {
    let Some((owner, _)) = attached_strand(world, holder.holder()) else {
        return false;
    };
    destroy_rope(world, &owner, Some(player), None, !player.is_creative());
    true
}

/// `RopeItem.attachRope`: the winch of the two owns the strand; two
/// winches cannot be tied together.
pub fn attach_rope(world: &Arc<World>, first: BlockPos, second: BlockPos, drop_item: bool) -> bool {
    let (Some(a), Some(b)) = (Holder::at(world, &first), Holder::at(world, &second)) else {
        return false;
    };
    if a.is_winch() && b.is_winch() {
        return false;
    }
    let (owner, target) = if b.is_winch() { (&b, &a) } else { (&a, &b) };
    if !create_rope(world, owner, target, drop_item) {
        return false;
    }
    for holder in [&a, &b] {
        let at = holder.position().to_centered_f64();
        play_named_sound(
            world,
            "minecraft:block.wool.place",
            SoundCategory::Blocks,
            &at,
            0.5,
            1.0,
            None,
        );
    }
    true
}

/// `RopeBreakPacket.handle`: the player breaks the strand of that id, and
/// gets its coupling back.
pub fn break_rope(player: &Arc<Player>, data: &[u8]) {
    let Some(id) = Uuid::from_slice(data).ok() else {
        return;
    };
    let world = player.world();
    let Some(owner) = world
        .rope_owner(id)
        .and_then(|owner| Holder::at(&world, &owner))
    else {
        return;
    };
    destroy_rope(&world, &owner, Some(player), None, !player.is_creative());
}

/// `RopeRidingPacket.handle`: hanging on a rope is not falling, and the
/// player is noted as hanging, or as let go. The client moves the player.
pub fn ride_rope(player: &Arc<Player>, data: &[u8]) {
    let Some(stop) = data.get(16) else {
        return;
    };
    player.living_entity.fall_distance.store(0.0);
    crate::mods::create::kinetics::chain_conveyor::keep_hanging(player, *stop != 0);
}

/// `S:ClientboundRopeDataPacket`: the interpolation tick, the owner, the
/// strand's id, its points, and where its ends are held.
#[must_use]
pub fn rope_data(interpolation_tick: i32, owner: &BlockPos, strand: &Strand) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&interpolation_tick.to_be_bytes());
    buf.extend_from_slice(&owner.as_long().to_be_bytes());
    buf.extend_from_slice(&strand.id.as_u128().to_be_bytes());
    buf.extend_from_slice(&(strand.points.len() as i32).to_be_bytes());
    for point in &strand.points {
        for value in point {
            buf.extend_from_slice(&value.to_be_bytes());
        }
    }
    buf.push(u8::from(true));
    buf.extend_from_slice(&strand.start.block.as_long().to_be_bytes());
    buf.push(u8::from(true));
    buf.extend_from_slice(&strand.end.block.as_long().to_be_bytes());
    buf
}

/// `S:ClientboundRopeStoppedPacket`: the owner.
#[must_use]
pub fn rope_stopped(owner: &BlockPos) -> [u8; 8] {
    owner.as_long().to_be_bytes()
}

/// The winch as the threshold switch's `ThresholdSwitchObservable`: the
/// rope's reach, 0 to the range; nothing for any other block.
#[must_use]
pub fn threshold_level(world: &World, block: &BlockPos) -> Option<(i32, i32, i32)> {
    let winch = RopeWinchBlockEntity::own(&world.get_block_entity(block)?)?;
    let current = winch
        .holder
        .strand()
        .map_or(0, |strand| strand.current_extension() as i32);
    Some((current, 0, MAX_ROPE_RANGE as i32))
}

/// Simulated's `RopeConnectorBlockEntity`: a plain holder.
pub struct RopeConnectorBlockEntity {
    position: BlockPos,
    holder: RopeHolder,
}

impl RopeConnectorBlockEntity {
    /// A fresh connector at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            holder: RopeHolder::default(),
        }
    }

    pub fn own(entity: &Arc<dyn BlockEntity>) -> Option<Arc<Self>> {
        let entity: Arc<dyn BlockEntity> = Arc::clone(entity);
        Arc::downcast::<Self>(entity).ok()
    }

    /// `RopeStrandHolderBehavior.tick`: a strand read from the NBT comes
    /// to the manager, which `queuedLevelAddition` is for.
    fn tick(&self, world: &Arc<World>) {
        if let Some(strand) = self.holder.strand() {
            world.rope_strand_added(strand.id, self.position);
        }
    }
}

impl BlockEntity for RopeConnectorBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.holder.write(nbt, false);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let connector = Self::new(position);
        connector.holder.read(nbt);
        connector
    }

    fn resource_location(&self) -> &'static str {
        CONNECTOR_ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`: what the client draws the attached look from.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.holder.write(&mut nbt, true);
        Some(nbt)
    }

    /// `RopeHolderBlock.onRemove` over `IBE.onRemove`: the behaviour's
    /// `destroy`.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        holder_removed(world, &Holder::Connector(self));
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// What the winch remembers of a stretched rope: `stretchTimer`,
/// `stretched` and `stretchedLastTick`.
#[derive(Default)]
struct Stretch {
    timer: i32,
    stretched: bool,
    stretched_last_tick: bool,
}

/// Simulated's `RopeWinchBlockEntity`: a holder that turns, and winds.
pub struct RopeWinchBlockEntity {
    position: BlockPos,
    kinetic: KineticCell,
    holder: RopeHolder,
    stretch: Mutex<Stretch>,
}

impl RopeWinchBlockEntity {
    /// A fresh winch at `position`, as placing one leaves it.
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            kinetic: Mutex::new(KineticData::default()),
            holder: RopeHolder::default(),
            stretch: Mutex::new(Stretch::default()),
        }
    }

    pub fn own(entity: &Arc<dyn BlockEntity>) -> Option<Arc<Self>> {
        let entity: Arc<dyn BlockEntity> = Arc::clone(entity);
        Arc::downcast::<Self>(entity).ok()
    }

    fn lock_kinetic(&self) -> MutexGuard<'_, KineticData> {
        self.kinetic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getMovementSpeed`: how far the rope moves this tick, in blocks.
    #[must_use]
    pub fn movement_speed(&self) -> f32 {
        kinetics::convert_to_linear(kinetics::cell_speed(&self.kinetic))
            .clamp(-MAX_MOVEMENT, MAX_MOVEMENT)
    }

    /// `RopeWinchBlockEntity.tick`: the kinetic block's tick, then the
    /// rope's reach follows the turning.
    fn tick(&self, world: &Arc<World>) {
        if let Some(strand) = self.holder.strand() {
            world.rope_strand_added(strand.id, self.position);
        }
        if kinetics::blocks::count_down(&mut self.lock_kinetic(), false) {
            world
                .kinetics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .attend(self.position);
        }
        let Some(mut strand) = self.holder.strand() else {
            return;
        };
        if !self.holder.owns_rope() {
            return;
        }
        self.update_extension(world, &mut strand);
        self.holder.set_strand(Some(strand));
    }

    /// `updateRopeStrandExtension`: the winch's reach follows its turning
    /// until the rope is stretched past what it takes, and never past the
    /// range; points come and go at the winch's end as the reach passes a
    /// segment's length.
    fn update_extension(&self, world: &Arc<World>, strand: &mut Strand) {
        let mut movement = f64::from(self.movement_speed());
        let desired = strand.extension_goal
            + strand.points.len().saturating_sub(MIN_POINTS) as f64 * SEGMENT_LENGTH;
        let current = strand.current_extension();
        let mut stretch = self
            .stretch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stretch.stretched = current > desired * (1.0 + MAX_ROPE_STRETCH);
        if stretch.stretched {
            // `triggerOverStressedEffect` is the client's own.
            if stretch.timer == 0 {
                stretch.timer = rand::random_range(5 * 20..=15 * 20);
                play_named_sound(
                    world,
                    STRETCH_SOUND,
                    SoundCategory::Blocks,
                    &self.position.to_centered_f64(),
                    0.1,
                    0.8 + rand::random::<f32>() * 0.2,
                    None,
                );
            }
            movement = movement.max(0.0);
        }
        stretch.stretched_last_tick = stretch.stretched;
        drop(stretch);
        if current > MAX_ROPE_RANGE {
            movement = movement.min(0.0);
        }
        let mut extension = strand.extension_goal + movement;
        if extension < SEGMENT_LENGTH && strand.points.len() == MIN_POINTS {
            extension = SEGMENT_LENGTH;
        } else {
            while extension < 0.0 {
                strand.points.remove(0);
                extension += SEGMENT_LENGTH;
                if extension < SEGMENT_LENGTH && strand.points.len() == MIN_POINTS {
                    extension = SEGMENT_LENGTH;
                    break;
                }
            }
            let shown = world.shown_in_world(self.attachment_point(world));
            while extension > SEGMENT_LENGTH {
                strand.points.insert(0, [shown.x, shown.y, shown.z]);
                extension -= SEGMENT_LENGTH;
            }
            if extension < SEGMENT_LENGTH && strand.points.len() <= MIN_POINTS {
                extension = SEGMENT_LENGTH;
            }
        }
        strand.extension_goal = extension;
    }

    /// `getAttachmentPoint`: the block's middle, in its own level.
    #[must_use]
    fn attachment_point(&self, _world: &World) -> Vector3<f64> {
        self.position.to_centered_f64()
    }
}

impl KineticEntity for RopeWinchBlockEntity {
    fn kinetic(&self) -> &KineticCell {
        &self.kinetic
    }

    /// `calculateStressApplied` and `calculateAddedStressCapacity`: the
    /// winch's config entries are zero.
    fn stress_capacity(&self, _world: &Arc<World>, _entity: &Arc<dyn BlockEntity>) -> f32 {
        0.0
    }
}

impl BlockEntity for RopeWinchBlockEntity {
    fn tick(&self, world: &Arc<World>) {
        self.tick(world);
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.holder.write(nbt, false);
        kinetics::write_nbt(&self.lock_kinetic(), nbt);
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let winch = Self::new(position);
        winch.holder.read(nbt);
        *winch.lock_kinetic() = kinetics::read_nbt(nbt);
        winch
    }

    fn resource_location(&self) -> &'static str {
        WINCH_ENTITY
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    /// `getUpdateTag`.
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.holder.write(&mut nbt, true);
        Some(nbt)
    }

    /// `remove`: the rope goes with the winch, and its network lets go.
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        holder_removed(world, &Holder::Winch(Arc::clone(&self)));
        let entity: Arc<dyn BlockEntity> = self;
        kinetics::removed(world, &entity);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `AbstractDirectionalAxisBlock.getStateForPlacement`.
fn on_place(args: &OnPlaceArgs<'_>) -> BlockStateId {
    let entity = args.player.get_entity();
    // `direction` is the way to the block the player clicked, the other way
    // round from the face: `getClickedFace` is its opposite.
    placed(
        args.block,
        args.direction.opposite(),
        entity.get_horizontal_facing(),
        entity.is_sneaking(),
    )
    .map_or(args.block.default_state.id, |state| state.id)
}

/// `RopeHolderBlock.useItemOn`: the wrench turns the block, and shears cut
/// the rope tied to this holder.
fn use_with_item(args: &UseWithItemArgs<'_>) -> BlockActionResult {
    if wrench::is_wrench(args.item_stack) {
        return wrench::use_on(args);
    }
    if !mods::item_has_tag(args.item_stack.item, DESTROYS_ROPE) {
        return BlockActionResult::PassToDefaultBlockAction;
    }
    match Holder::at(args.world, args.position) {
        Some(holder) if shear_rope(args.world, &holder, args.player) => {
            BlockActionResult::SuccessServer
        }
        _ => BlockActionResult::Fail,
    }
}

/// Simulated's `RopeConnectorBlock`.
pub struct RopeConnectorBlock;

impl BlockMetadata for RopeConnectorBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[CONNECTOR_BLOCK])
    }
}

impl BlockBehaviour for RopeConnectorBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        on_place(&args)
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_with_item(&args)
    }
}

/// Simulated's `RopeWinchBlock`: a kinetic block about the way its bar runs.
pub struct RopeWinchBlock;

impl BlockMetadata for RopeWinchBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("simulated", &[WINCH_BLOCK])
    }
}

impl BlockBehaviour for RopeWinchBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        on_place(&args)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        kinetics::reset(args.world, args.position);
    }

    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        use_with_item(&args)
    }
}

/// The block a `rope_first_connection` component names.
const fn block_pos_of(tag: &NbtTag) -> Option<BlockPos> {
    let NbtTag::IntArray(words) = tag else {
        return None;
    };
    let [x, y, z] = words.as_slice() else {
        return None;
    };
    Some(BlockPos::new(*x, *y, *z))
}

/// Simulated's `RopeItem`: the coupling that ties two holders together.
pub struct RopeCouplingItem;

impl ItemMetadata for RopeCouplingItem {
    fn ids() -> Box<[u16]> {
        crate::mods::ported_items("simulated", &[COUPLING_ITEM])
    }
}

impl ItemBehaviour for RopeCouplingItem {
    /// `useOn`: sneaking forgets the first holder; on a free holder, the
    /// stack remembers it; on a second one, the rope goes between them and
    /// the stack is spent.
    fn use_on_block(
        &self,
        item: &mut ItemStack,
        player: &Player,
        location: BlockPos,
        _face: BlockDirection,
        _cursor_pos: Vector3<f32>,
        _block: &Block,
        _server: &Server,
    ) -> BlockActionResult {
        let world = player.world();
        let Some(component) = mods::data_component_type_id(FIRST_CONNECTION) else {
            return BlockActionResult::Pass;
        };
        if player.get_entity().is_sneaking() {
            item.remove_modded_component(component);
            return BlockActionResult::SuccessServer;
        }
        if Holder::at(&world, &location).is_none_or(|holder| holder.holder().is_attached()) {
            return BlockActionResult::Pass;
        }
        let Some(first) = item.get_modded_component(component).and_then(block_pos_of) else {
            item.set_modded_component(
                component,
                NbtTag::IntArray(vec![location.0.x, location.0.y, location.0.z]),
            );
            return BlockActionResult::SuccessServer;
        };
        let creative = player.is_creative();
        let attached = attach_rope(&world, first, location, !creative);
        item.remove_modded_component(component);
        if attached && !creative {
            item.decrement(1);
        }
        BlockActionResult::SuccessServer
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// How the coupling's data component travels.
pub(crate) fn register_components() {
    register_modded_component(FIRST_CONNECTION, ModdedComponentCodec::BlockPos);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strand_keeps_its_id_its_points_and_its_attachments_in_nbt() {
        let id = Uuid::from_u128(0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
        let on = Uuid::from_u128(0xFEDC_BA98_7654_3210_0123_4567_89AB_CDEF);
        let strand = Strand {
            id,
            points: vec![[1.0, 64.5, -2.0], [1.4, 64.5, -2.0], [2.4, 64.5, -2.0]],
            start: RopeAttachment {
                point: RopeAttachmentPoint::Start,
                sub_level: Some(on),
                block: BlockPos::new(1, 64, -2),
            },
            end: RopeAttachment {
                point: RopeAttachmentPoint::End,
                sub_level: None,
                block: BlockPos::new(1_280_003, 64, -2),
            },
            extension_goal: 0.4,
            networked: Vec::new(),
            stopped: false,
            tracking: Vec::new(),
        };
        let holder = RopeHolder::default();
        holder.set_strand(Some(strand.clone()));
        holder.owner.store(true, Ordering::Relaxed);
        let mut nbt = NbtCompound::new();
        holder.write(&mut nbt, false);
        assert_eq!(nbt.get_bool("OwnStrand"), Some(true));
        let read = nbt
            .get_compound("Strand")
            .and_then(read_strand)
            .expect("strand");
        assert_eq!(read, strand);
        // The client's packet says who owns the strand, not the strand.
        let mut client = NbtCompound::new();
        holder.write(&mut client, true);
        assert_eq!(client.get_bool("OwnStrand"), Some(true));
        assert!(client.get("Strand").is_none());
        // A strand with one attachment is no strand.
        let mut cut = strand_tag(&strand);
        cut.put_list("attachments", vec![NbtTag::Compound(NbtCompound::new())]);
        assert!(read_strand(&cut).is_none());
    }

    #[test]
    fn a_strand_syncs_when_a_point_moved_a_tenth_of_a_sixteenth_or_came_and_went() {
        let mut strand = Strand {
            id: Uuid::new_v4(),
            points: vec![[0.0, 64.5, 0.0], [1.0, 64.5, 0.0]],
            start: RopeAttachment {
                point: RopeAttachmentPoint::Start,
                sub_level: None,
                block: BlockPos::new(0, 64, 0),
            },
            end: RopeAttachment {
                point: RopeAttachmentPoint::End,
                sub_level: None,
                block: BlockPos::new(1, 64, 0),
            },
            extension_goal: 1.0,
            networked: Vec::new(),
            stopped: false,
            tracking: Vec::new(),
        };
        assert!(strand.needs_sync());
        strand.just_synced();
        assert!(!strand.needs_sync());
        strand.points[1][1] += 0.005;
        assert!(!strand.needs_sync());
        strand.points[1][1] += 0.01;
        assert!(strand.needs_sync());
        strand.just_synced();
        strand.points[1][1] = 64.5;
        strand.points.push([2.0, 64.5, 0.0]);
        assert!(strand.needs_sync());
        assert_eq!(strand.current_extension(), 2.0);
    }

    #[test]
    fn a_rope_packet_carries_the_tick_the_owner_the_id_the_points_and_the_ends() {
        // `ClientboundRopeDataPacket.write`: an int, a block position, a
        // uuid, the count, the points as doubles, and each end as a flag
        // and a block position.
        let owner = BlockPos::new(247, 250, 244);
        let strand = Strand {
            id: Uuid::from_u128(0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210),
            points: vec![[1.0, 64.5, -2.0], [1.4, 64.5, -2.0]],
            start: RopeAttachment {
                point: RopeAttachmentPoint::Start,
                sub_level: None,
                block: BlockPos::new(-3, 70, 1_000_003),
            },
            end: RopeAttachment {
                point: RopeAttachmentPoint::End,
                sub_level: Some(Uuid::new_v4()),
                block: BlockPos::new(5, 71, -2),
            },
            extension_goal: 0.4,
            networked: Vec::new(),
            stopped: false,
            tracking: Vec::new(),
        };
        let data = rope_data(5, &owner, &strand);
        assert_eq!(&data[..4], &5i32.to_be_bytes());
        assert_eq!(&data[4..12], &owner.as_long().to_be_bytes());
        assert_eq!(&data[12..28], &strand.id.as_u128().to_be_bytes());
        assert_eq!(&data[28..32], &2i32.to_be_bytes());
        assert_eq!(&data[32..40], &1.0f64.to_be_bytes());
        assert_eq!(&data[72..80], &(-2.0f64).to_be_bytes());
        assert_eq!(data[80], 1);
        assert_eq!(&data[81..89], &strand.start.block.as_long().to_be_bytes());
        assert_eq!(data[89], 1);
        assert_eq!(&data[90..98], &strand.end.block.as_long().to_be_bytes());
        assert_eq!(data.len(), 98);
        // The stop packet is the owner alone.
        assert_eq!(rope_stopped(&owner), owner.as_long().to_be_bytes());
    }
}
