use std::sync::Arc;

use pumpkin_data::game_rules::{GameRule, GameRuleRegistry, GameRuleValue};
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::core::bool::BoolArgumentType;
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};

const DESCRIPTION: &str = "Sets or queries a game rule value.";
const PERMISSION: &str = "minecraft:command.gamerule";

/// How the value of a game rule named the pre-26.x way is kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Legacy {
    /// The rule itself.
    Same,
    /// The rule's opposite: `disableRaids` is `raids` negated.
    Negated,
    /// Whether fire spreads at all: the radius around players it spreads
    /// within, zero for no spread.
    Fire,
}

/// The names vanilla gave the game rules before 26.x, as 1.21.1 clients and
/// datapacks spell them (`GameRules`), and what each became.
const LEGACY: &[(&str, GameRule, Legacy)] = &[
    (
        "announceAdvancements",
        GameRule::ShowAdvancementMessages,
        Legacy::Same,
    ),
    (
        "blockExplosionDropDecay",
        GameRule::BlockExplosionDropDecay,
        Legacy::Same,
    ),
    (
        "commandBlockOutput",
        GameRule::CommandBlockOutput,
        Legacy::Same,
    ),
    (
        "commandModificationBlockLimit",
        GameRule::MaxBlockModifications,
        Legacy::Same,
    ),
    (
        "disableElytraMovementCheck",
        GameRule::ElytraMovementCheck,
        Legacy::Negated,
    ),
    ("disableRaids", GameRule::Raids, Legacy::Negated),
    ("doDaylightCycle", GameRule::AdvanceTime, Legacy::Same),
    ("doEntityDrops", GameRule::EntityDrops, Legacy::Same),
    (
        "doFireTick",
        GameRule::FireSpreadRadiusAroundPlayer,
        Legacy::Fire,
    ),
    (
        "doImmediateRespawn",
        GameRule::ImmediateRespawn,
        Legacy::Same,
    ),
    ("doInsomnia", GameRule::SpawnPhantoms, Legacy::Same),
    ("doLimitedCrafting", GameRule::LimitedCrafting, Legacy::Same),
    ("doMobLoot", GameRule::MobDrops, Legacy::Same),
    ("doMobSpawning", GameRule::SpawnMobs, Legacy::Same),
    ("doPatrolSpawning", GameRule::SpawnPatrols, Legacy::Same),
    ("doTileDrops", GameRule::BlockDrops, Legacy::Same),
    (
        "doTraderSpawning",
        GameRule::SpawnWanderingTraders,
        Legacy::Same,
    ),
    ("doVinesSpread", GameRule::SpreadVines, Legacy::Same),
    ("doWardenSpawning", GameRule::SpawnWardens, Legacy::Same),
    ("doWeatherCycle", GameRule::AdvanceWeather, Legacy::Same),
    ("drowningDamage", GameRule::DrowningDamage, Legacy::Same),
    (
        "enderPearlsVanishOnDeath",
        GameRule::EnderPearlsVanishOnDeath,
        Legacy::Same,
    ),
    ("fallDamage", GameRule::FallDamage, Legacy::Same),
    ("fireDamage", GameRule::FireDamage, Legacy::Same),
    (
        "forgiveDeadPlayers",
        GameRule::ForgiveDeadPlayers,
        Legacy::Same,
    ),
    ("freezeDamage", GameRule::FreezeDamage, Legacy::Same),
    (
        "globalSoundEvents",
        GameRule::GlobalSoundEvents,
        Legacy::Same,
    ),
    ("keepInventory", GameRule::KeepInventory, Legacy::Same),
    (
        "lavaSourceConversion",
        GameRule::LavaSourceConversion,
        Legacy::Same,
    ),
    ("logAdminCommands", GameRule::LogAdminCommands, Legacy::Same),
    (
        "maxCommandChainLength",
        GameRule::MaxCommandSequenceLength,
        Legacy::Same,
    ),
    (
        "maxCommandForkCount",
        GameRule::MaxCommandForks,
        Legacy::Same,
    ),
    (
        "maxEntityCramming",
        GameRule::MaxEntityCramming,
        Legacy::Same,
    ),
    (
        "mobExplosionDropDecay",
        GameRule::MobExplosionDropDecay,
        Legacy::Same,
    ),
    ("mobGriefing", GameRule::MobGriefing, Legacy::Same),
    (
        "naturalRegeneration",
        GameRule::NaturalHealthRegeneration,
        Legacy::Same,
    ),
    (
        "playersNetherPortalCreativeDelay",
        GameRule::PlayersNetherPortalCreativeDelay,
        Legacy::Same,
    ),
    (
        "playersNetherPortalDefaultDelay",
        GameRule::PlayersNetherPortalDefaultDelay,
        Legacy::Same,
    ),
    (
        "playersSleepingPercentage",
        GameRule::PlayersSleepingPercentage,
        Legacy::Same,
    ),
    (
        "projectilesCanBreakBlocks",
        GameRule::ProjectilesCanBreakBlocks,
        Legacy::Same,
    ),
    ("randomTickSpeed", GameRule::RandomTickSpeed, Legacy::Same),
    ("reducedDebugInfo", GameRule::ReducedDebugInfo, Legacy::Same),
    (
        "sendCommandFeedback",
        GameRule::SendCommandFeedback,
        Legacy::Same,
    ),
    (
        "showDeathMessages",
        GameRule::ShowDeathMessages,
        Legacy::Same,
    ),
    (
        "snowAccumulationHeight",
        GameRule::MaxSnowAccumulationHeight,
        Legacy::Same,
    ),
    (
        "spectatorsGenerateChunks",
        GameRule::SpectatorsGenerateChunks,
        Legacy::Same,
    ),
    ("spawnRadius", GameRule::RespawnRadius, Legacy::Same),
    (
        "tntExplosionDropDecay",
        GameRule::TntExplosionDropDecay,
        Legacy::Same,
    ),
    ("universalAnger", GameRule::UniversalAnger, Legacy::Same),
    (
        "waterSourceConversion",
        GameRule::WaterSourceConversion,
        Legacy::Same,
    ),
];

impl Legacy {
    /// The value the command takes for this name, from the stored one.
    const fn show(self, stored: GameRuleValue<&i64, &bool>) -> GameRuleValue<i64, bool> {
        match (self, stored) {
            (Self::Negated, GameRuleValue::Bool(value)) => GameRuleValue::Bool(!*value),
            (Self::Fire, GameRuleValue::Int(radius)) => GameRuleValue::Bool(*radius != 0),
            (_, GameRuleValue::Int(value)) => GameRuleValue::Int(*value),
            (_, GameRuleValue::Bool(value)) => GameRuleValue::Bool(*value),
        }
    }

    /// What to store for the boolean `value` given under this name.
    fn store(self, defaults: &GameRuleRegistry, value: bool) -> GameRuleValue<i64, bool> {
        match (self, defaults.get(&GameRule::FireSpreadRadiusAroundPlayer)) {
            (Self::Negated, _) => GameRuleValue::Bool(!value),
            (Self::Fire, GameRuleValue::Int(default)) => {
                GameRuleValue::Int(if value { *default } else { 0 })
            }
            _ => GameRuleValue::Bool(value),
        }
    }
}

/// A game rule as the command names it: the rule, the name the feedback
/// shows, and how its value reads under that name.
#[derive(Clone)]
struct Named {
    rule: GameRule,
    name: String,
    legacy: Legacy,
}

impl Named {
    const fn new(name: String, rule: GameRule, legacy: Legacy) -> Self {
        Self { rule, name, legacy }
    }

    /// Whether the value under this name is a boolean.
    fn is_bool(&self, registry: &GameRuleRegistry) -> bool {
        self.legacy == Legacy::Fire || matches!(registry.get(&self.rule), GameRuleValue::Bool(_))
    }
}

struct QueryExecutor(Named);

impl CommandExecutor for QueryExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let key = TextComponent::text(self.0.name.clone());
        let level_info = context.server().level_info.load();
        let game_rule = self.0.legacy.show(level_info.game_rules.get(&self.0.rule));
        let game_rule_i32_value = match game_rule {
            GameRuleValue::Int(value) => value.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            GameRuleValue::Bool(value) => value as i32,
        };
        let value = TextComponent::text(game_rule.to_string());
        drop(level_info);

        context.source.send_feedback(
            TextComponent::translate_cross(
                "commands.gamerule.query",
                "commands.gamerule.query",
                [key, value],
            ),
            false,
        );

        Ok(game_rule_i32_value)
    }
}

/// Stores `value` under `named`'s rule and answers with `named`'s name and
/// `shown`, the value as it was given.
fn set_rule(
    context: &CommandContext,
    named: &Named,
    value: GameRuleValue<i64, bool>,
    shown: String,
) -> i32 {
    let result = match value {
        GameRuleValue::Int(value) => value.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        GameRuleValue::Bool(value) => value as i32,
    };
    let current_info = context.server().level_info.load();
    let mut new_info = (**current_info).clone();
    match (new_info.game_rules.get_mut(&named.rule), value) {
        (GameRuleValue::Int(stored), GameRuleValue::Int(value)) => *stored = value,
        (GameRuleValue::Bool(stored), GameRuleValue::Bool(value)) => *stored = value,
        _ => {}
    }
    context.server().level_info.store(Arc::new(new_info));

    if named.rule == GameRule::SpectatorsGenerateChunks {
        let server = context.server();
        for world in server.worlds.load().iter() {
            for player in world.players.load().iter() {
                if player.is_spectator() {
                    player.update_chunk_tickets_for_gamemode();
                }
            }
        }
    }

    context.source.send_feedback(
        TextComponent::translate_cross(
            "commands.gamerule.set",
            "commands.gamerule.set",
            [
                TextComponent::text(named.name.clone()),
                TextComponent::text(shown),
            ],
        ),
        true,
    );
    result
}

struct SetIntExecutor(Named);

impl CommandExecutor for SetIntExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let arg_value = IntegerArgumentType::get(context, "value")? as i64;
        Ok(set_rule(
            context,
            &self.0,
            GameRuleValue::Int(arg_value),
            arg_value.to_string(),
        ))
    }
}

struct SetBoolExecutor(Named);

impl CommandExecutor for SetBoolExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let arg_value = BoolArgumentType::get(context, "value")?;
        let stored = self.0.legacy.store(&GameRuleRegistry::default(), arg_value);
        Ok(set_rule(context, &self.0, stored, arg_value.to_string()))
    }
}

/// `/gamerule <name> [value]` for one name.
fn branch(named: Named, registry: &GameRuleRegistry) -> LiteralArgumentBuilder {
    let rule_literal = literal(named.name.clone()).executes(QueryExecutor(named.clone()));
    if named.is_bool(registry) {
        rule_literal.then(argument("value", BoolArgumentType).executes(SetBoolExecutor(named)))
    } else {
        rule_literal
            .then(argument("value", IntegerArgumentType::any()).executes(SetIntExecutor(named)))
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let mut cmd = command("gamerule", DESCRIPTION).requires(PERMISSION);
    let rule_registry = GameRuleRegistry::default();

    for rule in GameRule::all() {
        let named = Named::new(rule.to_string(), rule.clone(), Legacy::Same);
        cmd = cmd.then(branch(named, &rule_registry));
    }
    for (name, rule, legacy) in LEGACY {
        let named = Named::new((*name).to_string(), rule.clone(), *legacy);
        cmd = cmd.then(branch(named, &rule_registry));
    }

    dispatcher.register(cmd);
}
