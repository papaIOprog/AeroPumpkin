//! Create's turntable: what stands on a turning one turns with it. `C:` is
//! `com.simibubi.create.content.kinetics.turntable`.

use std::sync::atomic::Ordering;

use pumpkin_data::{BlockId, BlockState};

use crate::block::{
    BlockBehaviour, BlockMetadata, OnEntityCollisionArgs, PathComputationType, PlacedArgs,
};

/// Create's `TurntableBlock`.
pub struct TurntableBlock;

impl BlockMetadata for TurntableBlock {
    fn ids() -> Box<[BlockId]> {
        crate::mods::ported_blocks("create", &[super::blocks::TURNTABLE])
    }
}

impl BlockBehaviour for TurntableBlock {
    /// `KineticBlock.onPlace`: the block looks for what turns it.
    fn placed(&self, args: PlacedArgs<'_>) {
        super::reset(args.world, args.position);
    }

    /// `entityInside`: what stands on a turning turntable turns with it. A
    /// player is turned by their own client (`TurntableHandler`).
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        entity_inside(&args);
    }

    fn is_pathfindable(&self, _state: &BlockState, _kind: PathComputationType) -> bool {
        false
    }
}

fn entity_inside(args: &OnEntityCollisionArgs<'_>) {
    let entity = args.entity;
    let base = entity.get_entity();
    // Standing on it, not jumping, and above its plate.
    if !base.on_ground.load(Ordering::Relaxed) || base.velocity.load().y > 0.0 {
        return;
    }
    if base.pos.load().y < f64::from(args.position.0.y) + 0.5 {
        return;
    }
    let Some(turntable) = args.world.get_block_entity(args.position) else {
        return;
    };
    // `convertToAngular`: degrees a tick.
    let Some(speed) = super::speed(&turntable) else {
        return;
    };
    let speed = speed * 3.0 / 10.0;
    if speed == 0.0 || entity.get_player().is_some() {
        return;
    }
    if entity.get_living_entity().is_some() {
        let head = base.head_yaw.load() - speed;
        base.body_yaw.store(head);
        base.head_yaw.store(head);
        base.on_ground.store(false, Ordering::Relaxed);
    }
    base.yaw.store(base.yaw.load() - speed);
}
