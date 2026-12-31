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

//! Global function registrars. These are attached to every newly-loaded
//! script so the bundled `scripts/global.lua` works out of the box.
//!
//! The C# `LoadGlobals` helper does the same thing: it wires up
//! `GetWorldManager`, `GetStaticActor(ById)`, `GetItemGamedata`, etc.

use std::sync::{Arc, Mutex};

use mlua::{Function, Lua, MultiValue, Value};

use super::catalogs::Catalogs;
use super::command::CommandQueue;
use super::userdata::{
    LuaGatherResolver, LuaItemData, LuaRecipeResolver, LuaRegionalLeveResolver, LuaWorldManager,
};

/// Install the global functions referenced by `scripts/global.lua`.
pub fn install_globals(
    lua: &Lua,
    queue: Arc<Mutex<CommandQueue>>,
    catalogs: Arc<Catalogs>,
) -> mlua::Result<()> {
    let globals = lua.globals();

    // GetWorldManager() → LuaWorldManager
    {
        let queue = queue.clone();
        let f = lua.create_function(move |_, _: ()| {
            Ok(LuaWorldManager {
                queue: queue.clone(),
            })
        })?;
        globals.set("GetWorldManager", f)?;
    }

    // GetLuaInstance() → LuaWorldManager (scripts call OnSignal on this)
    {
        let queue = queue.clone();
        let f = lua.create_function(move |_, _: ()| {
            Ok(LuaWorldManager {
                queue: queue.clone(),
            })
        })?;
        globals.set("GetLuaInstance", f)?;
    }

    // GetWorldMaster() — scripts expect an opaque actor reference; the
    // command layer doesn't need it yet, so we return nil. Installing the
    // symbol prevents `nil call` errors.
    {
        let f = lua.create_function(|_, _: ()| Ok(Value::Nil))?;
        globals.set("GetWorldMaster", f)?;
    }

    // IsSeasonalEventActive(name) / IsSeasonalQuestOpen(questId): the
    // seasonal-event switch (settings/events.toml, `!event`).
    {
        let f = lua.create_function(|_, name: String| Ok(crate::seasonal::is_active(&name)))?;
        globals.set("IsSeasonalEventActive", f)?;
        let f = lua.create_function(|_, quest: u32| Ok(crate::seasonal::quest_open(quest)))?;
        globals.set("IsSeasonalQuestOpen", f)?;
        // VanishSeasonalActor(actorId, seconds): hide an event NPC from
        // every player for a while (an imp after its riddle); false when
        // the actor belongs to no event.
        let f = lua.create_function(|_, (actor_id, seconds): (u32, u64)| {
            Ok(crate::seasonal::vanish(actor_id, seconds))
        })?;
        globals.set("VanishSeasonalActor", f)?;
        // GetEorzeaHour(): the Eorzean hour of day, 0-23.
        let f = lua.create_function(|_, _: ()| Ok(crate::seasonal::eorzea_hour()))?;
        globals.set("GetEorzeaHour", f)?;
        // GetSpecialEventWork(): the special event work 9 the server sends
        // the client now (`SetSpecialEventWork`; 20 while the Atomos event
        // runs), so a script can follow what the client's own menus show.
        let f = lua.create_function(|_, _: ()| Ok(crate::seasonal::special_event_work()))?;
        globals.set("GetSpecialEventWork", f)?;
        // BazaarEnabled(): `[economy] player_bazaar` (#914).
        let f = lua.create_function(|_, _: ()| Ok(crate::gameplay::current().player_bazaar))?;
        globals.set("BazaarEnabled", f)?;
    }

    // QuestExp(questId): the EXP a tier-reward quest pays, exactly what the
    // client's offer window shows (#736; see `quest_exp`).
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, quest_id: u32| {
            Ok(crate::quest_exp::quest_exp(&cats, quest_id))
        })?;
        globals.set("QuestExp", f)?;
    }

    // GetStaticActor(name) / GetStaticActorById(id) — return the actor id
    // registered under that name, or nil if unknown. A miss is warn-logged:
    // scripts pass the result straight into client delegates, and a nil
    // actor argument on the wire crashes the client to character select
    // (the baderon.lua DftSea incident, 2026-07-03).
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, name: String| {
            let id = cats
                .static_actors
                .read()
                .ok()
                .and_then(|s| s.get(&name).copied());
            if id.is_none() {
                tracing::warn!(name, "GetStaticActor: unknown static actor (returning nil)");
            }
            // Userdata, NOT a bare integer: scripts feed the result into
            // client delegates, and only userdata coerces to the ActorId
            // wire type (0x06) in `value_to_command_arg` — an integer
            // marshals as 0x00 and crashes the client (see LuaStaticActor).
            Ok(id.map(|actor_id| crate::lua::userdata::LuaStaticActor { actor_id }))
        })?;
        globals.set("GetStaticActor", f)?;
    }
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, id: u32| {
            let s = cats.static_actors.read().ok();
            Ok(s.and_then(|map| {
                map.iter()
                    .find_map(|(name, actor_id)| (*actor_id == id).then(|| name.clone()))
            }))
        })?;
        globals.set("GetStaticActorById", f)?;
    }

    // GetItemGamedata(id) → LuaItemData | nil
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, id: u32| {
            let items = cats.items.read().ok();
            Ok(items.and_then(|m| {
                m.get(&id).map(|item| LuaItemData {
                    id: item.id,
                    name: item.name.clone(),
                    stack_size: item.stack_size,
                    item_level: item.item_level,
                    equip_level: item.equip_level,
                    price: item.price,
                    sell_price: item.sell_price,
                    icon: item.icon,
                    rarity: item.rarity,
                    is_unique: item.is_rare,
                })
            }))
        })?;
        globals.set("GetItemGamedata", f)?;
    }

    // Host economy settings (`[economy]` in map.toml, crate::gameplay).
    // ShopBuyPrice(itemId, retailTotal, quantity): the gil a shop charges,
    // never below what an NPC pays back for the same items.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, (item_id, retail, quantity): (u32, i64, i64)| {
            let sell_back = cats
                .items
                .read()
                .ok()
                .and_then(|m| m.get(&item_id).map(|i| i64::from(i.sell_price)))
                .unwrap_or(0)
                .saturating_mul(quantity.max(1));
            Ok(crate::gameplay::current().shop_buy_price(retail, sell_back))
        })?;
        globals.set("ShopBuyPrice", f)?;
    }
    // ChocoboPrice(retail): a chocobo gil cost.
    {
        let f = lua.create_function(|_, retail: i64| {
            Ok(crate::gameplay::current().chocobo_price(retail))
        })?;
        globals.set("ChocoboPrice", f)?;
    }
    // ShardTradeInMarks(): guild marks a guild counter pays per shard
    // ([guild_marks] shard_trade_in; 0 = no trade-in).
    {
        let f = lua.create_function(|_, ()| Ok(crate::gameplay::current().shard_trade_in_marks))?;
        globals.set("ShardTradeInMarks", f)?;
    }
    // RaidLimitSeconds(minutes): a raid's time limit in seconds, its retail
    // minutes scaled by [raids] time_limit_multiplier. The raid directors'
    // on-screen countdown and the put-out clock (dungeon.lua) both use it.
    {
        let f = lua.create_function(|_, minutes: f64| {
            Ok(crate::raids::limit_seconds(
                minutes,
                crate::raids::multiplier(),
            ))
        })?;
        globals.set("RaidLimitSeconds", f)?;
    }

    // GetGuildleveGamedata(id) — returns a plain table of fields.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |lua, id: u32| -> mlua::Result<Value> {
            let Some(gd) = cats
                .guildleves
                .read()
                .ok()
                .and_then(|m| m.get(&id).cloned())
            else {
                return Ok(Value::Nil);
            };
            // the faction a completed leve gives credits to, and how many
            // (0, 0: none); the Commence window shows them (#853)
            let (faction, credits) =
                crate::leve::faction::completion_credits(&gd).unwrap_or((0, 0));
            let t = lua.create_table()?;
            t.set("id", gd.id)?;
            t.set("zoneId", gd.zone_id)?;
            t.set("name", gd.name)?;
            t.set("difficulty", gd.difficulty)?;
            t.set("leveType", gd.leve_type)?;
            t.set("rewardExp", gd.reward_exp)?;
            // battle and fieldcraft leves carry no amount; show the
            // one-star payout
            let gil = if gd.reward_gil == 0 && matches!(gd.class_type, 1 | 2) {
                crate::leve::battle::reward_gil(gd.level, 1).max(0) as u32
            } else {
                gd.reward_gil
            };
            // what the hand-in pays, with the host's gil rate
            let gil = crate::gameplay::current()
                .gil_reward(i64::from(gil))
                .clamp(0, i64::from(u32::MAX)) as u32;
            t.set("rewardGil", gil)?;
            t.set("classType", gd.class_type)?;
            t.set("location", gd.location)?;
            t.set("level", gd.level)?;
            t.set("aetheryte", gd.aetheryte)?;
            t.set("plateId", gd.plate_id)?;
            t.set("borderId", gd.border_id)?;
            t.set("timeLimit", gd.time_limit)?;
            t.set("favorCount", gd.favor_count)?;
            t.set("factionCreditRequired", gd.faction_credit_required)?;
            t.set("sponsorFaction", faction)?;
            t.set("sponsorCredits", credits)?;
            t.set("aimNum", gd.aim_num.to_vec())?;
            t.set("mob", gd.mobs.to_vec())?;
            Ok(Value::Table(t))
        })?;
        globals.set("GetGuildleveGamedata", f)?;
    }

    // GetGuildleveOffers(aetheryteClassId) — the leve set a levemete
    // offers for that camp: up to 8 battle leve ids (crate::leve::battle).
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, aetheryte: u32| -> mlua::Result<Vec<u32>> {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let offers = cats
                .guildleves
                .read()
                .map(|m| crate::leve::battle::offers(&m, aetheryte, now))
                .unwrap_or_default();
            tracing::debug!(aetheryte, ?offers, "GetGuildleveOffers");
            Ok(offers)
        })?;
        globals.set("GetGuildleveOffers", f)?;
    }

    // GetFactionStandingsOrder(aetheryteClassId) — the three factions, 1st
    // to 3rd, as that gate's "View faction standings" lists them: the
    // sponsor of its leves first (crate::leve::faction::standings_order).
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, aetheryte: u32| -> mlua::Result<Vec<u8>> {
            let sponsor = cats
                .guildleves
                .read()
                .ok()
                .and_then(|m| crate::leve::faction::area_sponsor(&m, aetheryte));
            Ok(crate::leve::faction::standings_order(sponsor).to_vec())
        })?;
        globals.set("GetFactionStandingsOrder", f)?;
    }

    // GetFieldLeveOffers(location, skill) — the fieldcraft leves a city's
    // levemete lists for a gathering class (location 1 Limsa Lominsa,
    // 2 Gridania, 3 Ul'dah; skill 39 Miner, 40 Botanist, 41 Fisher): up to
    // 8 ids near the player's `level` in that class, only those whose camp
    // zone has gathering points of the class's kind.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(
            move |_, (location, skill, level): (u8, u8, u16)| -> mlua::Result<Vec<u32>> {
                let zones: std::collections::HashSet<(u32, u32)> = cats
                    .gather_node_metadata
                    .read()
                    .map(|m| m.iter().map(|((z, _), v)| (*z, v.harvest_type)).collect())
                    .unwrap_or_default();
                Ok(cats
                    .guildleves
                    .read()
                    .map(|m| crate::leve::battle::field_offers(&m, location, skill, level, &zones))
                    .unwrap_or_default())
            },
        )?;
        globals.set("GetFieldLeveOffers", f)?;
    }

    // GetFactionLeveOffers(faction, level) — the faction leves (faction 1
    // Broken Blade, 2 Azeyma's Shields, 3 Horn and Hand) the levemete lists
    // at that level band: up to 8 ids (crate::leve::faction).
    {
        let cats = catalogs.clone();
        let f = lua.create_function(
            move |_, (faction, level): (u8, u32)| -> mlua::Result<Vec<u32>> {
                Ok(cats
                    .guildleves
                    .read()
                    .map(|m| {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or_default();
                        crate::leve::faction::offers(&m, faction, level, now)
                    })
                    .unwrap_or_default())
            },
        )?;
        globals.set("GetFactionLeveOffers", f)?;
    }

    // GetCompanyLeveOffer(gc, zoneId) — the GC leve an officer of Grand
    // Company `gc` (1 Maelstrom, 2 Twin Adder, 3 Immortal Flames) in that
    // zone offers right now, or nil.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(
            move |_, (gc, zone): (u8, u32)| -> mlua::Result<Option<u32>> {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or_default();
                Ok(cats
                    .guildleves
                    .read()
                    .ok()
                    .and_then(|m| crate::leve::battle::company_offer(&m, gc, zone, now)))
            },
        )?;
        globals.set("GetCompanyLeveOffer", f)?;
    }

    // GetRecipeResolver() → LuaRecipeResolver | nil. Mirrors Meteor's
    // `Server.ResolveRecipe()`. Returns `nil` if the recipe catalog
    // hasn't been loaded yet — CraftCommand.lua will simply fail its
    // first GetRecipeFromMats call, which is a better failure mode than
    // crashing the whole Lua VM.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, _: ()| {
            Ok(cats
                .recipe_resolver()
                .map(|resolver| LuaRecipeResolver { resolver }))
        })?;
        globals.set("GetRecipeResolver", f)?;
    }

    // GetGatherResolver() → LuaGatherResolver | nil. Exposed to
    // `DummyCommand.lua` (mining/logging/fishing) so the minigame
    // can look up a harvestNodeId's aim-slot pivot without the
    // pre-2026-04 hardcoded `harvestNodeContainer` / `harvestNodeItems`
    // tables. Nil when the catalog failed to load — the minigame
    // simply reports no drops, which is a better failure mode than
    // a crash.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, _: ()| {
            Ok(cats
                .gather_resolver()
                .map(|resolver| LuaGatherResolver { resolver }))
        })?;
        globals.set("GetGatherResolver", f)?;
    }

    // GetGatherNodeMetadata(zoneId, uniqueId) → { harvestNodeId,
    // harvestType } | nil. Resolves the CLICKED gather node's
    // per-spawn `(harvest_node_id, harvest_type)` from its
    // `(zone_id, unique_id)` actor identity, so `DummyCommand.lua`
    // can pick the right template + minigame for the node the player
    // actually struck instead of the hardcoded grade-2 tutorial mine.
    // Mirrors `WorldManager::gather_metadata` on the synchronous
    // catalog surface (Lua globals must not `await`). Returns `nil`
    // when the key is unknown — the caller keeps its tutorial-node
    // fallback. NOTE: the clicked node's identity is not yet threaded
    // into the harvest command event (see DummyCommand.lua), so live
    // callers currently pass the tutorial key; the binding is exercised
    // by tests until that plumbing lands.
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |lua, (zone_id, unique_id): (u32, String)| match cats
            .gather_node_metadata(zone_id, &unique_id)
        {
            Some(meta) => {
                let t = lua.create_table()?;
                t.set("harvestNodeId", meta.harvest_node_id)?;
                t.set("harvestType", meta.harvest_type)?;
                Ok(Value::Table(t))
            }
            None => Ok(Value::Nil),
        })?;
        globals.set("GetGatherNodeMetadata", f)?;
    }

    // `action` table — Tier 1 #2 C. Narrow Lua-driven combat
    // surface. Today only exposes `TryStatus` (buff/debuff/DoT
    // application); `DoAction` / full damage-resolution from Lua
    // remains deferred — retail scripts rarely custom-roll damage,
    // and the Rust battle dispatcher already owns the hot path.
    {
        let queue_ts = queue.clone();
        let action_tbl = lua.create_table()?;
        // action.TryStatus(sourceId, targetId, statusId, durationS,
        //                  magnitude?, tickMs?, tier?)
        // magnitude defaults to 0, tickMs to 0 (no DoT), tier to 0.
        let try_status = lua.create_function(
            move |_,
                  (source_id, target_id, status_id, duration_s, magnitude, tick_ms, tier): (
                u32,
                u32,
                u32,
                u32,
                Option<f64>,
                Option<u32>,
                Option<u8>,
            )| {
                super::command::CommandQueue::push(
                    &queue_ts,
                    super::command::LuaCommand::TryStatus {
                        source_actor_id: source_id,
                        target_actor_id: target_id,
                        status_id,
                        duration_s,
                        magnitude: magnitude.unwrap_or(0.0),
                        tick_ms: tick_ms.unwrap_or(0),
                        tier: tier.unwrap_or(0),
                    },
                );
                Ok(())
            },
        )?;
        action_tbl.set("TryStatus", try_status)?;
        globals.set("action", action_tbl)?;
    }

    // GetRegionalLeveResolver() → LuaRegionalLeveResolver | nil.
    // Tier 3 #13 Lua-binding pass — exposes the fieldcraft +
    // battlecraft catalog to levemete NPC scripts so they can
    // render the accept-menu UI + emit `HandInRegionalLeve` on a
    // completed leve. Nil when the catalog failed to load; scripts
    // should treat that the same way a missing `GetGatherResolver`
    // is treated (no leves available, dialog gracefully empty).
    {
        let cats = catalogs.clone();
        let f = lua.create_function(move |_, _: ()| {
            Ok(cats
                .regional_leve_resolver()
                .map(|resolver| LuaRegionalLeveResolver { resolver }))
        })?;
        globals.set("GetRegionalLeveResolver", f)?;
    }

    // `print` → tracing::debug (so scripts don't spam stdout).
    {
        let print_fn: Function = lua.create_function(|_, args: MultiValue| {
            let pieces: Vec<String> = args
                .into_iter()
                .map(|v| match v {
                    Value::String(s) => s.to_str().map(|c| c.to_string()).unwrap_or_default(),
                    Value::Integer(i) => i.to_string(),
                    Value::Number(n) => n.to_string(),
                    Value::Boolean(b) => b.to_string(),
                    Value::Nil => "nil".into(),
                    other => format!("{other:?}"),
                })
                .collect();
            tracing::debug!(target: "lua", "{}", pieces.join("\t"));
            Ok(())
        })?;
        globals.set("print", print_fn)?;
    }

    // `bit32` polyfill — Lua 5.2's `bit32` library was removed in
    // 5.3+, but every Meteor/garlemald script that touches bitfield
    // data (`battleutils.lua`, `hiteffect.lua`, `guildleve.lua`,
    // several `commands/gm/*.lua`) reaches for it. We polyfill the
    // four methods actually used (`band`, `bor`, `lshift`, `rshift`)
    // using Lua 5.4's native bitwise operators so the scripts parse
    // and run without a per-call rewrite. Vararg `band`/`bor` match
    // Lua 5.2 semantics (fold across N operands).
    {
        let bit32 = lua.create_table()?;
        let lshift: Function = lua.create_function(|_, (x, n): (i64, i64)| Ok(x << n))?;
        let rshift: Function = lua.create_function(|_, (x, n): (i64, i64)| Ok(x >> n))?;
        let band: Function = lua.create_function(|_, args: MultiValue| {
            let mut acc: i64 = -1; // all bits set
            for v in args {
                if let Value::Integer(i) = v {
                    acc &= i;
                }
            }
            Ok(acc)
        })?;
        let bor: Function = lua.create_function(|_, args: MultiValue| {
            let mut acc: i64 = 0;
            for v in args {
                if let Value::Integer(i) = v {
                    acc |= i;
                }
            }
            Ok(acc)
        })?;
        bit32.set("lshift", lshift)?;
        bit32.set("rshift", rshift)?;
        bit32.set("band", band)?;
        bit32.set("bor", bor)?;
        globals.set("bit32", bit32)?;
    }

    // GC promotion helpers — `PopulaceCompanyOfficer.lua` reads these
    // to size the rank-up dialogue (`playerRankUpCost`,
    // `playerNextRank`) and `PopulaceCompanyShop.lua` reads
    // `GetGCRankSealCap` to gate big-ticket items. All three are pure
    // functions of the input rank — no closure state needed, so they
    // share the catalogs Arc only nominally.
    {
        let f =
            lua.create_function(|_, rank: u8| Ok(crate::actor::gc::next_rank(rank).unwrap_or(0)))?;
        globals.set("GetNextGCRank", f)?;
    }
    {
        let f = lua.create_function(|_, rank: u8| Ok(crate::actor::gc::gc_promotion_cost(rank)))?;
        globals.set("GetGCPromotionCost", f)?;
    }
    {
        let f = lua.create_function(|_, rank: u8| Ok(crate::actor::gc::rank_seal_cap(rank)))?;
        globals.set("GetGCRankSealCap", f)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::ItemData;
    use std::collections::HashMap;

    // The shop sell flow reads `GetItemGamedata(id).sellPrice` as a field
    // (PopulaceShopSalesman.lua). It was nil, so every sale errored (#903).
    #[test]
    fn item_gamedata_carries_the_sell_price() {
        let catalogs = Arc::new(Catalogs::default());
        let mut items = HashMap::new();
        items.insert(
            8050125,
            ItemData {
                id: 8050125,
                name: "Linen Trousers".into(),
                sell_price: 3600,
                ..Default::default()
            },
        );
        catalogs.install_items(items);
        let lua = Lua::new();
        install_globals(
            &lua,
            Arc::new(Mutex::new(CommandQueue::default())),
            catalogs,
        )
        .unwrap();
        let (field, method, missing): (u32, u32, bool) = lua
            .load(
                "local d = GetItemGamedata(8050125)
                 return d.sellPrice, d:GetSellPrice(), GetItemGamedata(1) == nil",
            )
            .eval()
            .unwrap();
        assert_eq!((field, method, missing), (3600, 3600, true));
    }
}
