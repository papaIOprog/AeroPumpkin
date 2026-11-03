use pumpkin_data::entity::EntityStatus;
use pumpkin_protocol::bedrock::server::actor_event::ActorEventID;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;

use super::{Controls, Goal};
use crate::entity::ai::pathfinder::NavigatorGoal;
use crate::entity::ai::util::default_random_pos;
use crate::entity::mob::Mob;
use crate::entity::passive::abstract_horse::AbstractHorse;

pub struct RunAroundLikeCrazyGoal {
    goal_control: Controls,
    speed_modifier: f64,
    pos: Vector3<f64>,
}

impl RunAroundLikeCrazyGoal {
    #[must_use]
    pub const fn new(speed_modifier: f64) -> Self {
        Self {
            goal_control: Controls::MOVE,
            speed_modifier,
            pos: Vector3::new(0.0, 0.0, 0.0),
        }
    }
}

impl Goal for RunAroundLikeCrazyGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        if mob.is_tamed()
            || !mob.get_entity().has_passengers()
            || mob
                .as_abstract_horse()
                .is_some_and(AbstractHorse::is_mob_controlled)
        {
            return false;
        }
        let Some(pos) = default_random_pos::get_pos(mob, 5, 4) else {
            return false;
        };
        self.pos = pos;
        true
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        !mob.is_tamed() && !mob.is_navigator_idle() && mob.get_entity().has_passengers()
    }

    fn start(&mut self, mob: &dyn Mob) {
        let mob_pos = mob.get_entity().pos.load();
        let steered = mob.get_mob_entity().steered();
        let mut navigator = steered.navigator();
        navigator.set_progress(NavigatorGoal::new(mob_pos, self.pos, self.speed_modifier));
    }

    fn tick(&mut self, mob: &dyn Mob) {
        if mob.is_tamed() || mob.get_random().random_range(0..self.get_tick_count(50)) != 0 {
            return;
        }
        let Some(horse) = mob.as_abstract_horse() else {
            return;
        };
        let entity = mob.get_entity();
        let Some(passenger) = mob.get_mob_entity().first_passenger() else {
            return;
        };

        if passenger.get_player().is_some()
            && let Some(player) = entity
                .world
                .load()
                .get_player_by_id(passenger.get_entity().entity_id)
        {
            let temper = horse.get_temper();
            let max_temper = horse.get_max_temper();
            if max_temper > 0
                && mob.get_random().random_range(0..max_temper) < temper
                && mob.approve_taming(&player)
            {
                horse.tame_with_name(&player);
                return;
            }
            horse.modify_temper(5);
        }

        let world = entity.world.load();
        if let Some(mount) = world.get_entity_by_id(entity.entity_id) {
            entity.eject_passengers(&mount);
        }
        horse.make_mad();
        world.send_entity_status(
            entity,
            EntityStatus::TamingFailed,
            Some(ActorEventID::TamingFailed),
        );
    }

    fn controls(&self) -> Controls {
        self.goal_control
    }
}
