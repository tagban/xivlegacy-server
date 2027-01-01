# Combat formulas

Every number the map server uses to resolve a fight, what it reads, where it
lives and where it came from. When you change a formula, change this page in
the same pull request.

Most rolls live in [`map-server/src/battle/utils.rs`](../map-server/src/battle/utils.rs).
Stat derivation lives in [`map-server/src/actor/chara.rs`](../map-server/src/actor/chara.rs).
Commands and status effects run Lua in `scripts/lua/commands/` and `scripts/lua/effects/`.

## Where the numbers come from

Each formula is tagged with its source, so it's clear which ones to replace
if better 1.0 data turns up:

| Tag | Meaning |
|---|---|
| **pmeteor** | Ported from Project Meteor's C# (`Map Server/Actors/Chara/Ai/Utils/BattleUtils.cs`), which tried to match 1.x |
| **pmeteor, fixed** | pmeteor's formula with a bug fixed; the fix is described |
| **retail** | Fitted to retail 1.x battle captures (xivl-captures) |
| **ours** | Chosen here because no source has a number. Fair game for tuning |

`dlvl` below is `defender level − attacker level`, unless a row says otherwise.

## Order of a physical action

`finish_action_physical`:

1. Roll a miss against `hitRate`.
2. On a hit, Stoneskin absorbs first.
3. Roll crit, then block, then parry. The first one that succeeds sets the hit type.
4. Subtract mitigation (Defense, then Damage Taken Down).
5. Scale enmity by the command's `enmityModifier`.

Spells (`finish_action_spell`) apply Stoneskin, roll resist, then crit, apply
Stoneskin again (pmeteor does both) and then subtract mitigation. Status
effect hooks (below) run around these steps and can change any rate before
it is rolled.

## Rates

All rates are percent and are clamped to 0–100 unless noted.

| Rate | Formula | Source | Code |
|---|---|---|---|
| Hit | `80 + clamp(2 × (attacker level − defender level), −60, +15) + clamp(RawHitRate + skill accuracyModifier, −100, 100) − RawEvadeRate + 0.5 × (status Accuracy − status Evasion)` | 80 base: pmeteor. Level term: ours (#121). pmeteor clamped hit buffs to 0..100, so accuracy downs did nothing; negatives count here. Accuracy/Evasion term: ours (#128) | `get_hit_rate` |
| Crit | `10 + 0.16 × skill bonusCritRate + RawCritRate` | pmeteor | `get_crit_rate` |
| Parry | `10 + 0.1 × Parry + RawParryRate`; 0 with a shield or from behind | pmeteor | `get_parry_rate` |
| Block | `min(2.5 × dlvl + 5 + 0.1 × DEX + 0.2 × BlockRate, 25) + RawBlockRate`; needs a shield, 0 from behind | pmeteor | `get_block_rate` |
| Resist (spells and elemental actions) | `15 + RawResistRate + 0.25 × (status MagicEvasion − status MagicAccuracy)` | 15 base: pmeteor. Magic accuracy term: ours (#128) | `get_resist_rate`, `magic_resist_shift` |
| Status from a command | `statusChance` (0–1; above 1 always lands). A spell's chance below 1 moves by the same magic shift as resist | pmeteor; shift ours (#128) | `try_status` |

The miss roll uses `action.hitRate` as it stands after the hooks have run, so
Paralysis (25% of physical actions set to 0) and Presence of Mind (−20 from
the sides and back) take effect (#126).

**Resist tiers.** `try_resist` keeps rolling against the resist rate, halving
it each time, for up to four tiers: single, double, triple, full. Each tier
removes 25% of the damage. pmeteor kept the resisted share instead of the
dealt share, so a single resist dealt 25% and a full resist 100%. That is
fixed here (**pmeteor, fixed**). As in pmeteor's `ActionLanded`, single and
double resists count as "not landed" and triple as landed. #121 deliberately
left that alone.

**Status share only.** The #128 terms (Accuracy, Evasion, MagicAccuracy,
MagicEvasion, potency) count only what status effects add or take away
(`Character::status_mod_totals`, carried on `CombatView.status`). Players
also derive these stats from DEX, MND and PIE, and gear can add them, but
the base rates above were tuned without those values, and monsters have
none. Counting the full totals would retune every fight, so that is left
for later.

## Damage

| Step | Formula | Source | Code |
|---|---|---|---|
| Level modifier | `dlvl ≥ 0: 0.35 × dlvl + 0.225`, else `0.01 × dlvl + 0.25`; clamped 0–1 | pmeteor | `calculate_dlvl_modifier` |
| Physical damage taken | `(amount − levelMod × Defense) × (1 − DamageTakenDown / 100)` | pmeteor | `calculate_physical_damage_taken` |
| A monster's physical hit on a player | `max(0.15 × (hit + A), hit + A − k × (Defense + armor))`, then DamageTakenDown. See [Armor](#armor-863) | retail 1.20 tests for `k` at or below the player; the rest ours | `monster_hit_on_player` |
| Spell damage taken | `(amount − levelMod × (Defense + 0.67 × VIT + element resistance)) × (1 − DamageTakenDown / 100)` | pmeteor; elemental resistance term ours (#128). After patch 1.19, elements reduce damage taken. Negative resistance adds damage. Monster values: [Monster elements](#monster-elements-333) | `calculate_spell_damage_taken`, `elemental_resistance` |
| A monster's spell on a player | `max(0.15 × amount, amount − k × (Defense + 0.67 × VIT + element resistance))`, then DamageTakenDown. `k` as in [Armor](#armor-863); never less than the same spell from a lower-level caster. See [Monster spells](#monster-spells-on-players-865) | `k` from the retail 1.20 physical tests, used for magic: ours. Floor: ours. VIT and resistance terms: pmeteor | `monster_spell_on_player` |
| Crit | `amount × clamp(0.04 × dlvl² − 2 × dlvl + 1.20, 1.15, 1.75)` | pmeteor | `calculate_crit_damage` |
| Block | blocks `0.2% × Block + 0.1% × VIT` of the damage (all of it under Aegis Boon) | pmeteor | `calculate_block_damage` |
| Parry | deals 75% | pmeteor | `calculate_parry_damage` |
| Stoneskin | absorbs up to its remaining pool, which shrinks by what it took | pmeteor | `handle_stoneskin` |

Every amount is clamped to 0–9999.

Only the second row counts armor. Players' hits on monsters, allies' and
other NPCs' hits, and players' hits on each other use the first row with
`Defense` alone, as before #863. Spells never count armor.

### Armor (#863)

Armor Defense (`gamedata_items_armor.defense`, every equipped piece with a
value: body armor, shields, belts and the rest) goes into its own modifier,
`ArmorDefense`. The stat rebuild resets and re-sums it on login, equip,
unequip and class change. The attributes window's Defense (slot 18) is
`Defense + ArmorDefense`, which is what a monster's hit is checked against.

A monster's physical hit on a player (`monster_hit_on_player`):

```
d     = monster level − player level
k     = 0.235 + 0.0085 × d  (d ≤ 0; held at 0.15 below d = −10)
        0.235 + 0.010 × d   (d > 0, at most 1)
A     = 0.235 × (ordinaryArmor(monster level) + 0.667 × VIT(monster level))
hit   = the hit without the monster's VIT-only allowance (below)
taken = max(0.15 × (hit + A), hit + A − k × (Defense + ArmorDefense))
```

For a hit smaller than the monster's normal swing (a piece of a multi-hit,
a multiplier under 1), `A` and `k × Defense` shrink by the same share. A
move's multiplier never scales `A`. The result is also never less than the
same blow from any lower-level monster: far beyond the level's heavy armor,
the shallower slope below the player would otherwise let a weaker monster
hit harder.

`ordinaryArmor(L) = 30 + 0.15 × L²`: the median armor Defense in
`gamedata_items_armor` summed over the six armor slots by item level (51 at
10, 87 at 20, 148 at 30, 242 at 40, 406 at 50). At level 1 it is 30. The
seven classes' starter kits come to 21–28, and the race undergarments add
4, for 25–32.

| Number | Source |
|---|---|
| Damage taken falls linearly with Defense | **retail patch 1.20 community tests** (kanican "stat testing 3", bluegartr "Stats and how they work"; xivl-captures studies `kanican-tables`, `bluegartr-stat-tests`). Not 1.23b: no 1.23b capture shows a player's Defense |
| `k` = 0.235 at the same level, 0.0085 less a level below | **retail 1.20 tests**: 0.158 per point from a monster 10 below a level 50 conjurer, 0.179 at −7, 0.213 at −4, 0.228 at −1 |
| `k` held at 0.15 more than 10 levels below | **ours**: the 1.20 tests stop at −10 |
| `k` rises 0.010 a level above | **ours** (the 1.20 tests show 0.295 at +2 on a steeper raw curve we don't model) |
| Floor 15% of the hit | **ours**, sized to the 1.20 tests' floor of 35–42 against a +2 monster |
| `ordinaryArmor` | **ours**, from the item data above |
| A same-level swing takes about 7% of max HP in ordinary armor | **retail 1.23b** (a level 30 monster on a level 27 gladiator: 56–63) |

pmeteor's level modifier reads `dlvl` as defender − attacker, so on a
monster's hit a stronger monster made the player's Defense count more. The
1.20 slopes match pmeteor's numbers with `dlvl` = attacker − defender. The
new path uses the 1.20 slopes, and so do monster spells on players
([Monster spells](#monster-spells-on-players-865)).

Same-level swing, as a share of max HP (`battle_balance_auto_attacks`, all
seven classes):

| Level | No armor | Cloth (p10) | Ordinary | Heavy (p90) |
|---|---|---|---|---|
| 1 | 11–13% | 7–8% | 6–7% | 5–6% |
| 3 | 12–13% | 6–7% | 6–7% | 5–6% |
| 5 | 11–12% | 6% | 6–7% | 5% |
| 10 | 11–12% | 6–8% | 6–7% | 4–6% |
| 20 | 11% | 7–8% | 7% | 5–6% |
| 30 | 10–11% | 7–8% | 6–7% | 6–7% |
| 40 | 10–11% | 8% | 7% | 6–7% |
| 50 | 11% | 7–8% | 7% | 6% |

A monster below the player's level now hits for less a level, gradually:
a level 30 player in ordinary armor takes 67 from a level 30 swing, 55 at
level 27, 47 at 25 and 33 at 20. Before, the reversed level modifier took
it to 0 by about 5 levels down (level 20 player: 3 at −3, 0 at −5). Above
the player's level the numbers barely move (level 30: 80 at +3, 89 at +5;
before 80 and 90).

Before #863, armor didn't count and every player took about 7%. Monster TP
moves land within about 15% of their old size in ordinary armor (up to 20%
smaller at levels 10–20, where the dropped VIT allowance is large next to
HP), and `MONSTER_SKILL_MULTIPLIER` stays 1.8.

### Monster spells on players (#865)

Monsters cast no player spells (`server_battlenpc_spell_list` is empty).
Their spells are the magic-type moves in the skill lists: 1.8× or 2.5× a
swing, Memento Moogle at 5×, 7.5× and 10×, and three breaths with their own
potency (1300–1350 × (4 × level + 20)). On a player they now use
`monster_spell_on_player`:

```
k     = monster_hit_defense_share(caster level − player level)   (as for armor)
taken = max(0.15 × amount, amount − k × (Defense + 0.67 × VIT + element resistance))
```

The result is never less than the same spell from a lower-level caster,
scaled by `4 × level + 20`. That's the slowest-growing spell curve, so it
holds for every move. `Defense` here is `Modifier::Defense` (VIT-derived,
plus Protect): armor never counts on a spell. Players' spells on monsters,
allies' and NPCs' spells, and healing keep the formula above.

| Number | Source |
|---|---|
| Spells and elemental TP moves are cut by resist tiers (−25/−50/−75%) and by elemental resistance | **retail patch 1.20 community tests** (kanican "stat testing 2", bluegartr post 215) |
| No armor on spells | **ours**: no 1.20 test measured Defense or armor against magic |
| `k` by level gap | the 1.20 physical slopes (see [Armor](#armor-863)), used for magic: **ours** |
| Floor 15% | **ours**, the same as the melee floor |

Before #865, the reversed level modifier sent a lower caster's spell to 0
within 1–3 levels. Now a 1.8× move on a level 30 player, no buffs:

| Caster | 20 | 25 | 27 | 29 | 30 | 31 | 33 | 35 |
|---|---|---|---|---|---|---|---|---|
| Before | 0 | 15 | 27 | 80 | 119 | 124 | 141 | 159 |
| After | 64 | 88 | 99 | 111 | 118 | 124 | 137 | 152 |

At the same level every move stays within 2% of before. Protect II at
potency 25 still takes a level 30 move from 118 to 78.

### Auto-attack

`base = 0.4 × (WeaponDamagePower + 0.85 × STR + Attack)`, times a random
`0.96–1.04`, clamped 1–9999 (`attack_calculate_base_damage`).

Source: **pmeteor, fixed**, scaled to **retail**. pmeteor's live auto-attack is
a placeholder (`Random.Next(10) * 10`). This is the formula it sketched in a
comment in `weaponskill.lua`. That comment's spread reads `* 8`, a typo for
`* 0.08` (the text beside it says "~8% max deviation"). Our derived `Attack`
stands in for pmeteor's `0.65 × capped secondary stat`.

The `0.4` (`PHYSICAL_DAMAGE_SCALE`) is fitted to the retail 1.23b
`party_battle_leve` capture (xivl-captures `battle-result-actor-join`). There,
a level 27 gladiator's swings on level 30 monsters did 18–23, and the unscaled
sum gave about 3× that. Before it, a level 1–20 swing took 20–30% of a
same-level monster's HP and weaponskills one-shot them. Weaponskills scale off
this hit, so they shrink with it.

Past level 30 the scale grows 2% a level (`physical_damage_scale`: 0.4 up to
30, 0.56 at 50; **ours**). Without it, retail's steep monster HP curve (723
at 30, about 3216 at 50) left a level 50 swing at 2–4% of a same-level
monster. A level 50 pugilist now swings for about 162 (retail capture: 165).
Monster fallback stats divide by the same scale, so monster hits don't change.

### Balance targets (levels 1–20)

`battle_balance_auto_attacks` checks these at levels 1, 3, 5, 10, 15 and 20
for all seven classes, with real weapons, and monster swings in no armor,
cloth, ordinary and heavy armor for the level ([Armor](#armor-863)):

| Fight | Target | Now |
|---|---|---|
| A player's swing on a same-level monster | 5–15% of its HP | 6–13% (casters 6–7%, LNC and MRD 10–13%) |
| A monster's swing on a same-level player in ordinary armor | 5.5–9% of the player's HP | 6–7% (no armor 11–13%, heavy 4–6%) |
| Level 27 GLA on a level 30 monster | retail 18–23 | 17 |
| Level 30 monster on a level 27 GLA in ordinary armor | retail 56–63 | 63 |
| A weaponskill or attack spell (`battle_behavior_l20_numbers`) | 4–75% of a same-level monster's HP | 18–65% (PUG's retail 5× multipliers are at the top) |

A monster's TP move takes 17–24% of a same-level player's HP.

From 30 to 50 the same test (levels 30, 35 … 50) holds same-level swings at
4–10% (casters 3–6%) and monster swings at about 7%. The per-band command
tests (`battle_behavior_l30_numbers`, `_l40_`, `_l50_`) keep each weaponskill
and attack spell at 4–80% of a same-level monster's HP, and heals at most
70% of max HP (Benediction: all of it).

### Monster melee stats

Monsters whose pool and genus rows give no stats get fallback stats
(`monster_melee_stats`, **ours**, sized to retail):

- Melee power `0.07 × player HP at that level + 1.5 + 0.3 × level` is split a
  quarter, a half and a quarter over WeaponDamagePower, STR (÷ 0.85) and
  Attack, before the 0.4 scale. The `1.5 + 0.3 × level` is what a
  same-level player's VIT Defense takes off, so a same-level swing takes
  about 7% of a player's HP. Retail: a level 30 monster took 56–63 off a
  gladiator with 750 HP. On a player the hit drops that allowance and
  takes the armor allowance `A` instead ([Armor](#armor-863)). On allies
  and other NPCs it keeps it.
- Defense equals the level. With the full level modifier, a level 30 monster
  takes about 30 off a level 27 player's swing. At the same level it takes
  0.225 × level.

### Skill power (seed 291, #111)

`skill_amount`:

- **Spells, heals and stat-scaled abilities** (`magicPotency > 0`):
  `magicPotency / 1000 × (4 × level + 20 + mainStatMod × mainStat + secondStatMod × secondStat)`,
  times `0.96–1.04`. The potencies and stat weights come from the
  Meteor-era command workbook (**pmeteor**). The `4 × level + 20` term is
  fitted (**retail**): a level 26–27 Cure (1000, MND × 0.2) healed 151–166,
  and Second Wind (1550, INT × 0.5) about 205.
- **Physical weaponskills:** the user's own auto-attack hit times the
  command's `damageMultiplier` (**retail**: Fast Blade 3.1× for a gladiator,
  Heavy Swing 1.8× for a marauder). Skills with no capture use 2.5×
  (**ours**).
- Commands with no power data keep their `basePotency`.

### Magic potency (#128)

`apply_magic_potency` scales damage spells by AttackMagicPotency and heals by
HealingMagicPotency:

- Status effects use the ratio of the current value to the value without
  them. Cleric Stance (×1.2 to one, ×0.8 to the other) gives exactly those
  factors. An actor whose potency without effects is 0, such as a monster,
  takes 1% per point instead.
- Gear and traits add 1% per point. Before, they went into the ratio too, so
  the level 8 thaumaturge trait's +8 over an INT-derived 7 doubled every spell
  (Fire took 63% of a level 10 monster), and conjurer traits made a level 18
  Cure ×2.6.

The scale is clamped to 0.25–4. Source: **ours**.

### Monster elements (#333)

Each monster family has an element. It resists that element and is weak to
the one that overcomes it, on the FFXIV wheel: wind beats fire, fire beats
ice, ice beats wind, water beats earth, earth beats lightning and lightning
beats water. A fire-aligned bomb takes less from Fire and more from Aero.

- **Rows:** `server_battlenpc_genus_mods` holds one resistance and one
  weakness row per family (modifier ids 9–14). `server_battlenpc_pool_mods`
  overrides the genus where a genus mixes families: wolves and dogs in
  genus 3 (which also holds bandits and pirates), yarzons filed under the
  rodent genus, mites under the crab genus, the lightning and water
  elementals under the earth elemental genus, a few earth-aligned basilisks,
  peistes and fungi, and Man2g0's Spirit of the Wood (no element; its aspect
  does the work). Layers fold genus, then pool, then spawn; the more
  specific one wins per modifier (`BattleNpc::merge_modifier_layers`, loaded
  by `Database::load_battle_npc_mod_layers`; only `isMobMod = 0` rows).
- **Units:** monster rows hold a percent of a same-level base spell
  (`skill_level_base`, `4 × level + 20`). At spawn it becomes resistance
  points for the monster's level: `percent / 100 × (4 × level + 20) / 0.225`
  (`monster_elemental_resistance`). An equal-level caster's spell loses (or
  gains) about that percent before INT. The level modifier scales it like
  Defense: against a monster 1, 2, or 3+ levels above the caster it counts
  about 2.6, 4.1 or 4.4 times; against one 1–10 levels below, 1.07 down
  to 0.67 times.
- **Values:** ordinary families +5 / −5. Elementals, primals (Ifrit,
  Garuda) and bombs +15 / −10. For comparison, Protect II at potency 25 is
  166.75 points to every element, about 17% of a level 50 base spell.
- **Which element:** archived 1.0 Gamer Escape monster pages (2011–2012)
  give each monster an Element (Bomb: Fire; Wight Warrior, Revenant,
  Devilet, Forest Funguar: Ice). Families whose pages disagree take the
  majority. The weakness direction follows 1.0 forum tests (Feb 2012: every
  yarzon weak to fire, every marmot weak to water) and the FFXIV wheel. The
  magnitudes are guesses. Flytraps (15), people (29) and puddings (63) are
  mixed or unknown and have no rows.

Source: element per family **1.0 wiki archive**; magnitudes **ours**.

## Stats and pools

Players' primary stats are a **placeholder** (**ours**). The real 1.x growth
curves, race bases and guardian bonuses were never reversed, and pmeteor
leaves players at zero (`apply_player_stat_baseline`):

| Value | Formula |
|---|---|
| STR, VIT, DEX, INT, MND, PIE | `8 + 2 × level`, +2 to the two the class emphasizes |
| Max HP | `110 + 3.5 × level + 0.82 × level²` (**retail** fit: 126 at 3, 148 at 5, 758 at 26 and 750 at 27 in the captures; 2634 at 50 with gear) |
| Max MP | Casters (THM, CNJ): `80 + 20 × level`. Others: `50 + 12 × level`, enough for the ~280 MP abilities at 50 (#116) |
| TP | Max 3000 |

Gear `paramBonus` is added on top. Secondary stats are then derived
(`apply_player_stat_derivation`, **pmeteor** `Player.CalculateBaseStats`):

| From | To |
|---|---|
| STR × 0.667 | Attack |
| DEX × 0.667 | Accuracy |
| VIT × 0.667 | Defense |
| INT × 0.25 | AttackMagicPotency |
| MND × 0.25 | MagicAccuracy, HealingMagicPotency, EnhancementMagicPotency (the last added in #117 so Protect and Stoneskin have a size) |
| PIE × 0.25 | MagicEvasion, EnfeeblingMagicPotency |

pmeteor's `AddMod(Modifier.Hp, (float)Modifier.Vitality)` adds the enum's
value (a constant 4), not VIT, so it is skipped.

A stat recalc keeps spent HP and MP spent: a full pool stays full at the new
maximum, anything else is clamped (#126). Before #126, every status gain or
loss refilled both.

Auto-attack range is the AttackRange modifier when set. Otherwise it is
20 yalms for archers and 3 for everyone else (**ours**, #123).

## TP and enmity

| What | Formula | Source |
|---|---|---|
| TP per landed swing | `attack delay in seconds × 100` | pmeteor `Character.OnAttack` |
| TP from damage taken | `ceil(5 × e^(−0.0667 × level) × damage)` | pmeteor `Character.OnDamageTaken` |
| TP while sheathed | −90 per 3 s tick, down to 0 | pmeteor's comment on Regain ("−90 out of combat"); wired by us |
| Enmity | damage dealt × the command's `enmityModifier`; hooks can change the modifier (Shroud of Saints halves it) | pmeteor |

## NPC helpers (allies)

Allies (`allegiance` 1 battle NPCs: the opening fights' helpers, MSQ duty
helpers, escort charges) run the monster controller for swings, spells and
TP moves. On top of that, each one gets a role and a kit at spawn
(`battle/ally_ai.rs`, #334) from its actor class, pool job, script name and
level, out of the real `server_battle_commands` rows:

| Role | Who | What it does (ticker `ally_support_pass`) |
|---|---|---|
| Healer | `FighterAllyOpeningHealer` class or CNJ (23) | Raise (18) on a fallen player or ally, else its best cure (Cure; Cura from 30) on the lowest under 60% HP, else Protect (6) / Stoneskin (26) on whoever lacks them |
| Tank | PGL, GLA, MRD, LNC (2, 3, 4, 8) | its enmity move (GLA Flash 14, PGL Taunt 42, else Provoke) on the nearest foe whose top enmity isn't on a tank; like 1.20 Provoke it lands one point over the foe's top enmity, plus the move's own enmity |
| Damage | ARC, THM and anything else | the job's moves only |
| Escortee | script `escort_*` or Sisipu | the job's moves; never pulls foes, never joins a fight on its own |

Everyone also gets its job's weaponskills at its level as TP moves (and a
caster with no spell list its job's attack spells). An idle ally (not an
escortee) joins the nearest fight within 30 y whose foe is on a player or
an ally.

| Gate | Value | Source |
|---|---|---|
| Cure | at most every 10 s (`ALLY_HEAL_GAP_MS`) | ours (#330) |
| Buff | at most every 6 s (`ALLY_BUFF_GAP_MS`) | ours |
| Raise | at most every 30 s (`ALLY_RAISE_GAP_MS`) | ours; Raise's 300 s player recast is too long for a duty |
| Enmity move | the move's recast, capped at 6 s (`ALLY_ENMITY_GAP_MS`) | ours, like monsters' own TP-move gap |
| Floors | a healer always has Cure, a tank always has an enmity move (Provoke below its own) | ours: the opening helpers are level 1 |

`cargo test -p map-server ally_behavior -- --nocapture` runs each ally fight
and prints who the foes went after and what the helpers used.

## Ticks: regen, poison and onTick

Every 3 s (`COMBAT_TICK_INTERVAL_MS`), `regen_tick` moves the pools:

- HP by `Regen − RegenDown`;
- MP by `Refresh`;
- TP by `Regain`;
- plus the passive regen out of combat (`compute_passive_regen`, **ours**): 2% of max HP a tick with the weapon sheathed, 1% drawn (at least 1 HP). No MP regen, as in 1.x. Nothing while engaged or dead.

Regen, Poison, Aero, Bloodletter, Goring Blade and the songs work by setting
these modifiers in their `onGain`.

An effect with a tick interval (`tickMs` in `server_statuseffects`) also runs
its `onTick` on that interval (#126). Excruciate grows its crit bonus there,
Rampage sheds a stack and Blissful Mind banks MP.

## Command and effect scripts

The Lua side settles the status a command applies; Rust does the rolls.

- **Command setup** (`run_command_setup`) runs a command's `on*Start` and
  `onSkillFinish` and reads back `skill.statusId`, `statusDuration`,
  `statusMagnitude`, `statusTier` and `statusChance`. Examples: Protect's size
  is EnhancementMagicPotency; Regen's is `0.625 × potency − 109` (**pmeteor**, from a
  White Mage guide written for endgame gear), with a floor of
  `1 + level / 5` so low potency still heals (**ours**, #126). The script also sees
  the caster's statuses, so toggles (Rampage, Berserk, Cleric Stance, Power
  Surge) end their buff on reuse instead of reapplying it (#126).
- **Effect scripts** change modifiers in `onGain`; Rust records the net change
  and takes it off on loss (#112).
- **Combat hooks** (#119) run when the effect's flags ask for them
  (`ACTIVATE_ON_*` in [`status/flags.rs`](../map-server/src/status/flags.rs)):
  - `onCommandStart` and `onMagicCast` change the command before it rolls;
  - `onPreAction` changes the rates (as the attacker or the target);
  - `onHit`, `onCrit`, `onMiss`, `onEvade`, `onParry`, `onBlock`, `onDamageTaken` and `onHealed` react to the outcome;
  - `onCommandFinish` runs after the command resolves.
- **Command specials in Rust**: Benediction restores the target's full HP;
  Piercing Arrow's combo (longer Shadowbind) counts only from 8 yalms or more
  (`PIERCING_ARROW_COMBO_YALMS`, the client text's rule).
- **TP above the cost** (**ours**, no source): a physical weaponskill used
  with more TP than it costs deals `WS_BONUS_PER_1000_TP_OVER_COST` (5%) more
  per 1000 TP over. 1.0 spends only the cost, so the surplus stays.
- **Knockback**: a landed hit from a knockback move (level 1-3 in
  `server_battlenpc_skill_info.knockback`, #152) pushes the target
  `KNOCKBACK_YALMS_PER_LEVEL` (2, **ours**) yalms a level, straight away from
  the attacker (along its facing if they share a spot). The push walks the
  path in 0.5-yalm steps over the client's own collision floors
  (`map-server/src/terrain.rs`, a port of `tools/terrain/xivterrain.py`;
  field zones only) and stops before a step that climbs over 0.75 or drops
  over 2 yalms, or leaves the mesh, or lands under another floor 0.75-2.5
  yalms above (inside a ledge or raised rim, like Rivenroad's: #720). Without a 1.23b install
  (`XIVLEGACY_CLIENT_DIR` or `XIV_CLIENT`), or in a zone the terrain doesn't
  cover, the hit lands without the push: a blind push can end inside a wall or
  past an edge and under the floor (#720). The player is
  sent the in-zone warp SetActorPosition; others see a 0x00CF move.
  KnockbackImmune (Tempered Will, Enduring March) stops the push. The hit
  carries no knockback hit-effect bits: with them the 1.0 client knocks its
  player back again by itself, 7-10 yalms past the server's landing spot with
  no edge check (off Rivenroad's arena, #720).
- **Command scripts can add a status to the caster**
  (`caster.statusEffects.AddStatusEffect`): Cover gives the paladin Cover,
  so Enhanced Cover's MP on damage taken works.
- **Raging Strike** (`raging_strike2.lua`): each Light Shot hit adds
  `RAGING_STRIKE_ATTACK_PER_STACK` (10%, **ours**, no source) of the archer's
  Attack, up to 3 stacks; a missed Light Shot drops them all.
- **PREVENT_*** flags refuse the owner's own commands (text 32535), interrupt
  a cast in progress and stop movement or turning (#126).
- **Speed effects** scale MovementSpeed, and the client is sent the new run
  speed (0x00D0) when it changes (#126).

The audit of all 103 effects, with what each one changes, is the table in
[#126](https://github.com/tagban/xivlegacy-server/pull/126).

## EXP

| What | Formula | Source |
|---|---|---|
| Base EXP | `BASE_EXP[min(player, mob level)] × levelMod × party`; 0 when the mob is 20+ levels below | pmeteor `GetBaseEXP` |
| `levelMod` (`dlvl = mob − player`) | `dlvl ≥ 0: 1 + 0.2 × dlvl`, else `1 + 0.1 × dlvl + 0.0025 × dlvl²` | pmeteor |
| Party | 1.0 solo, 0.667 in a group of 2 or more | pmeteor (its own note says this isn't settled) |
| Link bonus | 0, 25, 50, 75, 100% for 0–4+ links | pmeteor |
| Chain bonus by tier | 0, 20, 25, 30, 40, 50% | pmeteor |
| Chain time limit by tier | 100, 80, 60, 20, 10 s | pmeteor |

## Not modeled yet

- Accuracy, evasion and potency from base stats and gear (see "Status share
  only" above). Monsters have no accuracy, evasion or potency of their own.
- Ammo use, so Refill has nothing to refill.
- Cover redirects only auto-attacks and single-target melee commands;
  multi-hit and AoE interactions are untested (pmeteor's own notes doubt them).
  A hit is redirected only while the paladin is alive, in the covered
  player's party, in the same zone and within 8 yalms (client text); leaving
  the party, dying or walking off ends the redirect at once, and the statuses
  run out on their 15-second timer.
- Real player growth curves (the stat table above is a placeholder).
- Crit potency and crit resilience (pmeteor has them commented out).
