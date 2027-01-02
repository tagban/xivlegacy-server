// garlemald-server — Rust port of a FINAL FANTASY XIV v1.23b server emulator (lobby/world/map)
// Copyright (C) 2026  Samuel Stegall
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Map server as a library.
//!
//! The map server is built as a `lib` + thin `bin` so its zone-simulation
//! and Lua content runtime can be driven in-process by tooling other than
//! the live network server, notably the `content-test` Lua quest-walkthrough
//! runner, which embeds [`lua::LuaEngine`] directly.
//!
//! `src/main.rs` is a one-line shim over [`run`]. The `lua` module is the
//! only intentionally-public surface today; everything else stays crate-private
//! and is reachable via `crate::` from within the lib (including the
//! `#[cfg(test)]` integration suite under `runtime`).

use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use tokio::io::{AsyncBufReadExt, BufReader};

mod achievement;
mod actor;
mod atomos;
mod autotranslate;
mod battle;
mod bazaar_plan;
mod bazaar_wanted;
mod bug_report;
mod command_actors;
mod command_permissions;
mod command_processor;
mod config;
mod content_instance;
mod crafting;
mod dalamud;
mod data;
mod database;
mod director;
mod drops;
mod dungeon_gates;
mod event;
mod gamedata;
mod gameplay;
mod gathering;
mod gm_tags;
mod group;
mod inventory;
mod jail;
mod leve;
mod linkshells;
mod modules;
mod parties;
mod trade;
mod trade_swap;
// The Lua content runtime is the one surface the in-process test harnesses
// (e.g. the `content-test` quest-walkthrough exe) link against.
pub mod journal_steps;
pub mod lua;
mod npc;
mod packets;
mod processor;
mod quest_cast;
mod quest_exp;
pub mod quest_rewards;
#[cfg(test)]
mod quest_spawn_links_tests;
mod raids;
mod runtime;
mod seasonal;
mod server;
mod social;
mod stack;
mod status;
mod terrain;
mod town_gates;
// Opt-in headless test-harness facade for the `content-test` runner, gated
// behind the `testkit` cargo feature so it never ships in the server build.
#[cfg(feature = "testkit")]
pub mod testkit;
mod world_manager;
mod worldchat;
mod zone;
mod zone_in_trace;

use crate::command_processor::CommandProcessor;
use crate::config::{Config, LaunchArgs};
use crate::database::Database;
use crate::lua::LuaEngine;
use crate::runtime::{ActorRegistry, GameTicker, TickerConfig};
use crate::world_manager::WorldManager;

/// Boot and run the live map server: load config, open the DB, populate the
/// Lua catalogs, spawn the game-loop ticker + GM console reader, and serve.
///
/// This is the body that used to live in `main()`; `src/main.rs` is now a
/// thin `#[tokio::main]` shim that just `await`s this.
pub async fn run() -> Result<()> {
    common::logging::init("[MAP]  ");
    common::packet_log::init("[MAP]  ");

    tracing::info!("==================================");
    tracing::info!("Garlemald: Map Server");
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
    tracing::info!("==================================");

    let args = LaunchArgs::parse();
    let smoke = args.smoke;
    // In smoke mode we never reach the accept loop, so also skip the stdin
    // reader that would otherwise sit blocked on `--smoke` runs.
    let no_console = args.no_console || smoke;
    tracing::debug!(config_override = ?args.config, "loading settings");
    let mut config = match Config::load(args.config.as_deref()) {
        Ok(cfg) => cfg,
        Err(e) => {
            if smoke {
                std::process::exit(common::smoke::smoke_fail(
                    "Map",
                    "config",
                    &e.to_string(),
                    common::smoke::EXIT_CONFIG,
                ));
            }
            return Err(e);
        }
    };
    config.apply_launch_args(args);
    tracing::info!(
        bind_ip = %config.bind_ip(),
        port = config.port(),
        world_id = config.world_id(),
        database = %common::sql::redact(&config.db_url()),
        script_root = %config.script_root().display(),
        load_from_database = config.load_from_database(),
        "config resolved"
    );

    match common::modules::enabled().and_then(|m| {
        modules::init(&m);
        command_permissions::init()?;
        seasonal::init()?;
        worldchat::init()?;
        jail::init()
    }) {
        Ok(()) => {}
        Err(e) => {
            if smoke {
                std::process::exit(common::smoke::smoke_fail(
                    "Map",
                    "config",
                    &e.to_string(),
                    common::smoke::EXIT_CONFIG,
                ));
            }
            return Err(e);
        }
    }

    tracing::info!(database = %common::sql::redact(&config.db_url()), "opening sqlite database");
    let db = match Database::open(&config.db_url()).await {
        Ok(db) => Arc::new(db),
        Err(e) => {
            if smoke {
                std::process::exit(common::smoke::smoke_fail(
                    "Map",
                    "database",
                    &e.to_string(),
                    common::smoke::EXIT_DATABASE,
                ));
            }
            return Err(e);
        }
    };
    runtime::monster_mode::set_log_db(db.clone());
    seasonal::set_overrides(db.load_event_overrides().await.unwrap_or_default());
    command_actors::init(
        db.command_static_actors().await.unwrap_or_default(),
        config.script_root(),
    );
    match db.ping().await {
        Ok(()) => tracing::info!("DB connection ok"),
        Err(e) => {
            if smoke {
                std::process::exit(common::smoke::smoke_fail(
                    "Map",
                    "database",
                    &e.to_string(),
                    common::smoke::EXIT_DATABASE,
                ));
            }
            tracing::error!(error = %e, "DB connection failed; aborting");
            return Err(e);
        }
    }

    gameplay::install(gameplay::Gameplay::from_config(&config));
    match db.load_drop_lists().await {
        Ok(lists) => {
            let rows: usize = lists.values().map(Vec::len).sum();
            tracing::info!(lists = lists.len(), rows, "monster drop lists loaded");
            drops::install(lists);
        }
        Err(e) => {
            tracing::warn!(error = %e, "monster drop lists failed to load: monsters drop nothing")
        }
    }

    crate::runtime::anima::configure(&config.anima);
    crate::atomos::configure(&config.atomos);
    crate::raids::configure(&config.raids);
    let world = Arc::new(WorldManager::new().with_world_settings(
        crate::world_manager::WorldSettings {
            dalamud_phase: config.world.dalamud_phase,
            dalamud_by_story: config.world.dalamud_by_story,
            weather_id: config.world.weather_id,
            weather_transition: config.world.weather_transition,
        },
    ));
    let registry = Arc::new(ActorRegistry::new());
    let lua = Arc::new(LuaEngine::new(config.script_root().to_path_buf()));

    // Populate the quest-metadata catalog the five-hook dispatcher reads
    // via `LuaEngine::catalogs().quest_script_name(id)` to turn quest ids
    // into `scripts/lua/quests/<prefix>/<name>.lua` paths. A missing
    // table is non-fatal: the catalog stays empty and hooks become
    // quiet no-ops instead of crashing the server.
    match db.get_quest_gamedata().await {
        Ok(quests) => {
            let count = quests.len();
            lua.catalogs().install_quests(quests);
            tracing::info!(count, "gamedata_quests catalog loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gamedata_quests load failed: quest hooks (onStart/onFinish/onStateChange) will be no-ops",
            );
        }
    }

    // Populate the item catalog used by (a) Lua's GetItemGamedata
    // global, (b) the gear-paramBonus summer on Player stat recalc.
    // Non-fatal: a missing catalog just means both of those call sites
    // silently no-op (no gear bonuses applied, Lua sees nil).
    match db.get_exclusive_item_ids().await {
        Ok(ids) => {
            tracing::info!(count = ids.len(), "exclusive (untradable) items loaded");
            crate::packets::send::actor_inventory::install_exclusive_items(ids);
        }
        Err(e) => {
            tracing::warn!(error = %e, "exclusive item list didn't load; no item shows Untradable")
        }
    }
    match db.get_full_durability().await {
        Ok(full) => {
            tracing::info!(count = full.len(), "item full condition loaded");
            crate::packets::send::actor_inventory::install_full_durability(full);
        }
        Err(e) => {
            tracing::warn!(error = %e, "item full condition didn't load; gear shows 0% condition")
        }
    }
    match db.get_item_gamedata().await {
        Ok(items) => {
            let count = items.len();
            let with_bonuses = items
                .values()
                .filter(|i| !i.gear_bonuses.is_empty())
                .count();
            lua.catalogs().install_items(items);
            tracing::info!(
                count,
                with_bonuses,
                "gamedata_items catalog loaded (items with parsed paramBonus gear_bonuses)"
            );
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gamedata_items load failed: Player gear stat bonuses will not apply",
            );
        }
    }

    // Populate the static-actor registry (gamedata_static_actors, seed
    // 069 — decoded from pmeteor's staticactors.bin). Every script
    // `GetStaticActor(name)` resolves against it; before this load
    // existed the map was EMPTY, so e.g. baderon.lua's DftSea
    // default-talk delegate marshalled a NIL quest actor and crashed
    // the client to character select (2026-07-03 capture, round 6).
    match db.load_static_actors().await {
        Ok(actors) => {
            let count = actors.len();
            lua.catalogs().install_static_actors(actors);
            tracing::info!(count, "static-actor registry loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gamedata_static_actors load failed: GetStaticActor() will return nil",
            );
        }
    }

    // Populate the battle-command catalog + the `(class, level)` side
    // index. The level-up pass in `runtime::quest_apply::apply_add_exp`
    // reads the side index via `Catalogs::commands_unlocked_at` to
    // emit "You learn X" game-messages on every ability unlock.
    // Non-fatal: a missing catalog silently skips the unlock
    // notifications.
    match db.load_global_battle_command_list().await {
        Ok((commands, by_level)) => {
            let command_count = commands.len();
            let indexed_tiers = by_level.len();
            lua.catalogs()
                .install_battle_commands_with_level_index(commands, by_level);
            tracing::info!(
                command_count,
                indexed_tiers,
                "server_battle_commands catalog loaded",
            );
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "server_battle_commands load failed: ability-unlock notifications disabled",
            );
        }
    }

    // Traits (`server_battle_traits`): the stat recalc gives a player
    // their class's traits up to their level, and command scripts ask
    // `HasTrait`. Non-fatal: without them nobody has a trait.
    match db.load_global_battle_trait_list().await {
        Ok((traits, _)) => {
            let trait_count = traits.len();
            lua.catalogs().install_battle_traits(traits);
            tracing::info!(trait_count, "server_battle_traits catalog loaded");
        }
        Err(e) => {
            tracing::warn!(error = %e, "server_battle_traits load failed");
        }
    }

    // Monster move and spell lists (`server_battlenpc_skill_list`): a
    // spawning BattleNpc takes the moves its level allows. Non-fatal:
    // without them monsters only swing.
    match db.load_monster_skill_lists().await {
        Ok(lists) => {
            let list_count = lists.len();
            lua.catalogs().install_monster_skill_lists(lists);
            tracing::info!(list_count, "server_battlenpc_skill_list catalog loaded");
        }
        Err(e) => {
            tracing::warn!(error = %e, "server_battlenpc_skill_list load failed");
        }
    }

    // Status-effect templates (`server_statuseffects`): battle commands
    // build the effects they apply from these, so flags such as Stance
    // and each status's overwrite rule come along. Non-fatal: without
    // the catalog the effects fall back to bare defaults.
    match db.load_global_status_effect_list().await {
        Ok(effects) => {
            let effect_count = effects.len();
            lua.catalogs().install_status_effects(effects);
            tracing::info!(effect_count, "server_statuseffects catalog loaded");
        }
        Err(e) => {
            tracing::warn!(error = %e, "server_statuseffects load failed");
        }
    }

    // Populate the crafting recipe + passive-guildleve catalogs used by
    // `CraftCommand.lua`. Both are non-fatal: if either load fails the
    // CraftJudge Lua flow simply fails the first GetRecipeResolver() or
    // getQuestGuildleve() call, and the rest of the server stays up.
    match db.load_recipes().await {
        Ok(resolver) => {
            let count = resolver.num_recipes();
            lua.catalogs().install_recipes(resolver);
            tracing::info!(count, "gamedata_recipes catalog loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gamedata_recipes load failed: CraftCommand.lua will not find any recipes",
            );
        }
    }
    match db.get_guildleve_gamedata().await {
        Ok(data) => {
            let count = data.len();
            lua.catalogs().install_guildleves(data);
            tracing::info!(count, "gamedata_guildleves catalog loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gamedata_guildleves load failed: battle leves unavailable",
            );
        }
    }
    match db.load_passive_guildleve_data().await {
        Ok(data) => {
            let count = data.len();
            lua.catalogs().install_passive_guildleves(data);
            tracing::info!(count, "gamedata_passivegl_craft catalog loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gamedata_passivegl_craft load failed: local crafting leves unavailable",
            );
        }
    }

    // Gathering catalog: DummyCommand.lua (mining/logging/fishing)
    // reads `GetGatherResolver():GetNode(id)` / `:BuildAimSlots(id)` to
    // pick drops for a clicked node. Load failure is non-fatal: Lua
    // falls through to the empty resolver and the minigame simply
    // reports no drops.
    match db.load_gather_resolver().await {
        Ok(resolver) => {
            let nodes = resolver.num_nodes();
            let items = resolver.num_items();
            lua.catalogs().install_gather_resolver(resolver);
            tracing::info!(nodes, items, "gather-node catalog loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gather-node catalog load failed: DummyCommand.lua will run with no drops",
            );
        }
    }

    // Per-node gather metadata snapshot. Same `server_gather_node_spawns`
    // rows the world manager materialises into live actors, but keyed by
    // `(zone_id, unique_id)` on the synchronous catalog surface so
    // `GetGatherNodeMetadata(zoneId, uniqueId)` can resolve the clicked
    // node's `(harvestNodeId, harvestType)` from Lua without `await`.
    // Load failure is non-fatal: the binding returns nil and
    // DummyCommand.lua keeps its tutorial-node fallback.
    match db.load_gather_node_spawns().await {
        Ok(rows) => {
            let mut metadata = std::collections::HashMap::new();
            for row in rows {
                if !crate::gathering::is_valid_harvest_type(row.harvest_type) {
                    continue;
                }
                metadata.insert(
                    (row.zone_id, row.unique_id),
                    crate::world_manager::GatherNodeMetadata {
                        harvest_node_id: row.harvest_node_id,
                        harvest_type: row.harvest_type,
                    },
                );
            }
            let count = metadata.len();
            lua.catalogs().install_gather_node_metadata(metadata);
            tracing::info!(count, "gather-node metadata snapshot loaded");
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "gather-node metadata load failed: GetGatherNodeMetadata will return nil",
            );
        }
    }

    // Regional leves (Tier 3 #13): fieldcraft + battlecraft. Progress
    // hooks in `runtime::quest_apply` resolve through
    // `GetRegionalLeveResolver()` to decide which active leve ticks on
    // a given gather / kill event. Load failure is non-fatal: the
    // hooks short-circuit to no-op when the resolver is absent.
    match db.load_regional_leve_resolver().await {
        Ok(resolver) => {
            let total = resolver.num_leves();
            let field = resolver.num_fieldcraft();
            let battle = resolver.num_battlecraft();
            lua.catalogs().install_regional_leve_resolver(resolver);
            tracing::info!(
                total,
                fieldcraft = field,
                battlecraft = battle,
                "regional-leve catalog loaded"
            );
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "regional-leve catalog load failed: fieldcraft/battlecraft leve progress will no-op",
            );
        }
    }

    if !smoke {
        worldchat::start(world.clone(), registry.clone(), db.clone());
    }

    let cmd = Arc::new(CommandProcessor::new(
        world.clone(),
        registry.clone(),
        db.clone(),
        lua.clone(),
    ));
    tracing::info!(path = ?config.script_root(), "lua engine initialised");

    // Phase-2 loaders: zones, private areas, entrances, seamless
    // boundaries. Skipped when the test harness flips
    // `load_from_database = false`.
    if config.load_from_database() {
        let bind_ip = config.bind_ip().to_string();
        let port = config.port();
        match world.load_from_database(&db, &bind_ip, port).await {
            Ok(()) => tracing::info!(zones = world.zone_count().await, "zones loaded"),
            Err(e) => {
                tracing::error!(error = %e, "world load failed; continuing with empty zones");
            }
        }
        // Phase-3 spawn pass: materialise NPCs from the seed rows the
        // zone loaders just populated. Requires `ActorClass` metadata
        // loaded from DB, so do that first.
        match db.load_actor_classes().await {
            Ok(classes) => {
                let battle_ids = std::collections::HashSet::<u32>::new();
                let npc_appearances = db.load_npc_appearances().await.unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "npc appearances load failed; NPCs will ship with model_id=0");
                    std::collections::HashMap::new()
                });
                tracing::info!(count = npc_appearances.len(), "npc appearances loaded");
                let ctx = crate::npc::SpawnContext {
                    world: &world,
                    registry: &registry,
                    actor_classes: &classes,
                    battle_class_ids: &battle_ids,
                    npc_appearances: &npc_appearances,
                };
                let spawned = ctx.spawn_all_actors().await;
                tracing::info!(count = spawned.len(), "npc spawn pass complete");
                let spawner = crate::processor::PacketProcessor {
                    db: db.clone(),
                    world: world.clone(),
                    registry: registry.clone(),
                    lua: Some(lua.clone()),
                    cmd: Some(cmd.clone()),
                };
                let monsters = spawner.spawn_zone_load_battle_npcs().await;
                tracing::info!(count = monsters, "zone-load battle npc spawn pass complete");
            }
            Err(e) => {
                tracing::warn!(error = %e, "actor classes load failed; skipping spawn pass");
            }
        }
    }

    // Spawn the game-loop ticker. Pass the Lua engine so combat-side
    // hooks (onKillBNpc on BattleNpc death) can fire from
    // `die_if_defender_fell` via the ticker's battle-event dispatch.
    tokio::spawn({
        let ticker = GameTicker::with_lua(
            TickerConfig::default(),
            world.clone(),
            registry.clone(),
            db.clone(),
            Some(lua.clone()),
        );
        async move {
            ticker.run().await;
        }
    });

    // Interactive console reader. Skipped when `--no-console` (or `--smoke`,
    // which never reaches the accept loop) so CI runs don't sit on stdin.
    if !no_console {
        tokio::spawn({
            let cmd = cmd.clone();
            async move {
                let stdin = BufReader::new(tokio::io::stdin());
                let mut lines = stdin.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::info!(%line, "[Console Input]");
                    if let Ok(response) = cmd.run(&line).await
                        && !response.is_empty()
                    {
                        tracing::info!(%response, "command result");
                    }
                }
            }
        });
    }

    // `--smoke`: config + DB + content catalogs are validated by this point.
    // The success marker is emitted by `server::run` *after* it binds the
    // listener (so map smoke also proves the port is bindable, mirroring
    // lobby/world/web); it returns before entering the accept loop.
    server::run(config, db, world, registry, lua, cmd, smoke).await
}
