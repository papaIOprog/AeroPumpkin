use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI32, Ordering::Relaxed},
};

use pumpkin_data::{
    data_component_impl::BucketEntityDataImpl, dye_color::DyeColor, item::Item,
    item_stack::ItemStack, sound::Sound,
};
use pumpkin_nbt::compound::NbtCompound;
use rand::RngExt;

use super::{
    abstract_fish::{AbstractFish, FishData},
    abstract_schooling_fish::{AbstractSchoolingFish, SchoolingFishData},
};
use crate::entity::{
    Entity, EntityBase,
    ai::goal::follow_flock_leader::FollowFlockLeaderGoal,
    bucketable::Bucketable,
    mob::{Mob, MobEntity, spawn::SpawnGroupData},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TropicalFishPattern {
    Kob,
    Flopper,
    Sunstreak,
    Stripey,
    Snooper,
    Glitter,
    Dasher,
    Blockfish,
    Brinely,
    Betty,
    Spotty,
    Clayfish,
}

impl TropicalFishPattern {
    pub const ALL: &'static [Self] = &[
        Self::Kob,
        Self::Flopper,
        Self::Sunstreak,
        Self::Stripey,
        Self::Snooper,
        Self::Glitter,
        Self::Dasher,
        Self::Blockfish,
        Self::Brinely,
        Self::Betty,
        Self::Spotty,
        Self::Clayfish,
    ];

    #[must_use]
    pub const fn id(&self) -> i32 {
        match self {
            Self::Kob => 0,
            Self::Flopper => 1,
            Self::Sunstreak => 256,
            Self::Stripey => 257,
            Self::Snooper => 512,
            Self::Glitter => 513,
            Self::Dasher => 768,
            Self::Blockfish => 769,
            Self::Brinely => 1024,
            Self::Betty => 1025,
            Self::Spotty => 1280,
            Self::Clayfish => 1281,
        }
    }

    #[must_use]
    pub const fn by_id(id: i32) -> Self {
        match id {
            0 => Self::Kob,
            1 => Self::Flopper,
            256 => Self::Sunstreak,
            257 => Self::Stripey,
            512 => Self::Snooper,
            513 => Self::Glitter,
            768 => Self::Dasher,
            769 => Self::Blockfish,
            1024 => Self::Brinely,
            1025 => Self::Betty,
            1280 => Self::Spotty,
            1281 => Self::Clayfish,
            _ => Self::Kob,
        }
    }
}

const TROPICAL_FISH_COMMON_VARIANTS: &[(TropicalFishPattern, DyeColor, DyeColor)] = &[
    (
        TropicalFishPattern::Stripey,
        DyeColor::Orange,
        DyeColor::Gray,
    ),
    (TropicalFishPattern::Flopper, DyeColor::Gray, DyeColor::Gray),
    (TropicalFishPattern::Flopper, DyeColor::Gray, DyeColor::Blue),
    (
        TropicalFishPattern::Clayfish,
        DyeColor::White,
        DyeColor::Gray,
    ),
    (
        TropicalFishPattern::Sunstreak,
        DyeColor::Blue,
        DyeColor::Gray,
    ),
    (TropicalFishPattern::Kob, DyeColor::Orange, DyeColor::White),
    (
        TropicalFishPattern::Spotty,
        DyeColor::Pink,
        DyeColor::LightBlue,
    ),
    (
        TropicalFishPattern::Blockfish,
        DyeColor::Purple,
        DyeColor::Yellow,
    ),
    (
        TropicalFishPattern::Clayfish,
        DyeColor::White,
        DyeColor::Red,
    ),
    (
        TropicalFishPattern::Spotty,
        DyeColor::White,
        DyeColor::Yellow,
    ),
    (
        TropicalFishPattern::Glitter,
        DyeColor::White,
        DyeColor::Gray,
    ),
    (
        TropicalFishPattern::Clayfish,
        DyeColor::White,
        DyeColor::Orange,
    ),
    (TropicalFishPattern::Dasher, DyeColor::Cyan, DyeColor::Pink),
    (
        TropicalFishPattern::Brinely,
        DyeColor::Lime,
        DyeColor::LightBlue,
    ),
    (TropicalFishPattern::Betty, DyeColor::Red, DyeColor::White),
    (TropicalFishPattern::Snooper, DyeColor::Gray, DyeColor::Red),
    (
        TropicalFishPattern::Blockfish,
        DyeColor::Red,
        DyeColor::White,
    ),
    (
        TropicalFishPattern::Flopper,
        DyeColor::White,
        DyeColor::Yellow,
    ),
    (TropicalFishPattern::Kob, DyeColor::Red, DyeColor::White),
    (
        TropicalFishPattern::Sunstreak,
        DyeColor::Gray,
        DyeColor::White,
    ),
    (
        TropicalFishPattern::Dasher,
        DyeColor::Cyan,
        DyeColor::Yellow,
    ),
    (
        TropicalFishPattern::Flopper,
        DyeColor::Yellow,
        DyeColor::Yellow,
    ),
];

const PATTERN_MASK: i32 = 0xFFFF;
const COLOR_MASK: i32 = 0xFF;
const BASE_COLOR_SHIFT: i32 = 16;
const PATTERN_COLOR_SHIFT: i32 = 24;
const COMMON_VARIANT_CHANCE: f64 = 0.9;

const fn pack_variant(
    pattern: TropicalFishPattern,
    base_color: DyeColor,
    pattern_color: DyeColor,
) -> i32 {
    pattern.id() & PATTERN_MASK
        | (base_color.id() as i32 & COLOR_MASK) << BASE_COLOR_SHIFT
        | (pattern_color.id() as i32 & COLOR_MASK) << PATTERN_COLOR_SHIFT
}

fn dye_color_by_id(id: i32) -> DyeColor {
    u8::try_from(id)
        .ok()
        .and_then(DyeColor::by_id)
        .unwrap_or(DyeColor::White)
}

fn get_base_color(packed: i32) -> DyeColor {
    dye_color_by_id(packed >> BASE_COLOR_SHIFT & COLOR_MASK)
}

fn get_pattern_color(packed: i32) -> DyeColor {
    dye_color_by_id(packed >> PATTERN_COLOR_SHIFT & COLOR_MASK)
}

const fn get_pattern(packed: i32) -> TropicalFishPattern {
    TropicalFishPattern::by_id(packed & PATTERN_MASK)
}

const DEFAULT_VARIANT: i32 =
    pack_variant(TropicalFishPattern::Kob, DyeColor::White, DyeColor::White);

pub struct TropicalFishEntity {
    pub mob_entity: MobEntity,
    fish_data: FishData,
    schooling_data: SchoolingFishData,
    variant: AtomicI32,
    is_school: AtomicBool,
}

impl TropicalFishEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mut mob_entity = MobEntity::new(entity);
        super::abstract_fish::initialize_fish_movement(&mut mob_entity);
        let mob_arc = Arc::new_cyclic(|weak: &std::sync::Weak<Self>| Self {
            mob_entity,
            fish_data: FishData::default(),
            schooling_data: SchoolingFishData::new(weak.clone()),
            variant: AtomicI32::new(DEFAULT_VARIANT),
            is_school: AtomicBool::new(true),
        });
        super::abstract_fish::register_fish_goals(&mob_arc.mob_entity);
        mob_arc
            .mob_entity
            .goals_selector
            .add_goal(5, Box::new(FollowFlockLeaderGoal::default()));

        mob_arc
    }

    fn get_packed_variant(&self) -> i32 {
        self.variant.load(Relaxed)
    }

    fn set_packed_variant(&self, packed: i32) {
        self.variant.store(packed, Relaxed);
        self.get_entity()
            .set_synced_data(pumpkin_data::tracked_data::tropical_fish::VARIANT, packed);
    }

    pub fn get_pattern(&self) -> TropicalFishPattern {
        get_pattern(self.get_packed_variant())
    }

    pub fn get_base_color(&self) -> DyeColor {
        get_base_color(self.get_packed_variant())
    }

    pub fn get_pattern_color(&self) -> DyeColor {
        get_pattern_color(self.get_packed_variant())
    }
}

impl Mob for TropicalFishEntity {
    crate::fish_mob_hooks!();
    crate::schooling_fish_mob_hooks!();

    fn finalize_spawn(
        &self,
        _world: &Arc<crate::world::World>,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        let mut group_data = self.finalize_school_spawn(group_data);
        let variant = if let Some(SpawnGroupData::TropicalFish { variant, .. }) = group_data {
            variant
        } else {
            let mut rng = self.get_random();
            if f64::from(rng.random::<f32>()) < COMMON_VARIANT_CHANCE {
                let (pattern, base_color, pattern_color) = TROPICAL_FISH_COMMON_VARIANTS
                    [rng.random_range(0..TROPICAL_FISH_COMMON_VARIANTS.len())];
                let variant = pack_variant(pattern, base_color, pattern_color);
                group_data = Some(SpawnGroupData::TropicalFish {
                    leader: self.schooling_data.self_reference.clone(),
                    variant,
                });
                variant
            } else {
                self.is_school.store(false, Relaxed);
                let pattern =
                    TropicalFishPattern::ALL[rng.random_range(0..TropicalFishPattern::ALL.len())];
                let base_color = DyeColor::ALL[rng.random_range(0..DyeColor::ALL.len())];
                let pattern_color = DyeColor::ALL[rng.random_range(0..DyeColor::ALL.len())];
                pack_variant(pattern, base_color, pattern_color)
            }
        };
        self.set_packed_variant(variant);
        group_data
    }

    fn is_max_group_size_reached(&self, _group_size: i32) -> bool {
        !self.is_school.load(Relaxed)
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.fish_write_nbt(nbt);
        nbt.put_int("Variant", self.get_packed_variant());
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.fish_read_nbt(nbt);
        let packed = nbt.get_int("Variant").unwrap_or(DEFAULT_VARIANT);
        self.set_packed_variant(pack_variant(
            get_pattern(packed),
            get_base_color(packed),
            get_pattern_color(packed),
        ));
    }

    fn mob_init_data_tracker(&self) {
        self.set_from_bucket(self.is_from_bucket());
        self.set_packed_variant(self.get_packed_variant());
    }
}

crate::impl_abstract_fish!(
    TropicalFishEntity,
    bucket: &Item::TROPICAL_FISH_BUCKET,
    flop: Sound::EntityTropicalFishFlop,
    ambient: Some(Sound::EntityTropicalFishAmbient),
    bucket_extra: {
        fn save_to_bucket_tag(&self, bucket: &mut ItemStack) {
            self.save_default_data_to_bucket_tag(bucket);
            let mut nbt = bucket
                .get_data_component::<BucketEntityDataImpl>()
                .and_then(|data| data.nbt.clone())
                .unwrap_or_default();
            nbt.put_int("BucketVariantTag", self.get_packed_variant());
            bucket.set_data_component(BucketEntityDataImpl { nbt: Some(nbt) });
        }

        fn load_from_bucket_tag(&self, nbt: &NbtCompound) {
            let entity = self.get_entity();
            let mob = self.get_mob_entity();
            if let Some(value) = nbt.get_bool("NoAI") {
                mob.set_no_ai(value);
            }
            if let Some(value) = nbt.get_bool("Silent") {
                entity.set_silent(value);
            }
            if let Some(value) = nbt.get_bool("NoGravity") {
                entity.set_has_no_gravity(value);
            }
            if let Some(value) = nbt.get_bool("Glowing") {
                entity.set_glowing(value);
            }
            if let Some(value) = nbt.get_bool("Invulnerable") {
                entity.set_invulnerable(value);
            }
            if nbt.get_bool("PersistenceRequired") == Some(true) {
                mob.persistence_required.store(true, Relaxed);
            }
            if let Some(health) = nbt.get_float("Health") {
                mob.living_entity.set_health(health);
            }
            if let Some(variant) = nbt.get_int("BucketVariantTag") {
                self.set_packed_variant(pack_variant(
                    get_pattern(variant),
                    get_base_color(variant),
                    get_pattern_color(variant),
                ));
            }
        }
    }
);
crate::impl_schooling_fish!(TropicalFishEntity);
