"""Generate the monster skill data files for xivlegacy-server.

Inputs: client move sheet (ZAM cache sheets.json, sheet 16), ZAM mob-page
sightings (zam_hits.json), modern Action data (modern.json from XIVAPI).
Outputs (into the repo): server_battle_commands rows for 1.0 monster moves,
server_battlenpc_skill_info (one row per move: family, evidence, modern
match), server_battlenpc_skill_list (family lists), pools skillListId.
"""
import json, os, re, sys, collections
from kinds import *

REPO = sys.argv[1]
C = '/Volumes/AppStorage/xivlegacy-reference-cache/'
sheet = json.load(open(C + 'sheets.json'))[16]['rows']
modern = json.load(open('modern.json'))
zam = json.load(open('zam_hits.json'))
# Archived (2012-13) Gamer Escape pages: move name -> family it names, and
# whether the page was already the ARR (2.0) version. From fetch_ge.py.
ge = json.load(open('ge_family.json')) if os.path.exists('ge_family.json') else {}
ge_arr = {k: v.get('arr') for k, v in json.load(open('ge3.json')).items()} if os.path.exists('ge3.json') else {}
# Modern (ARR+) users with levels, from consolegameswiki. From fetch_cgw.py.
cgw = json.load(open('cgw.json')) if os.path.exists('cgw.json') else {}

GENUS = {}
for l in open('genus.tsv'):
    g, n, k = l.rstrip('\n').split('\t')
    GENUS[int(g)] = n

# Moves an archived 1.0 Gamer Escape page says knock back ("knocking
# them back"), with a guessed strength 1-5 (the client's knockback
# hit-effect levels). Dream Bubble is wind damage + knockback, not sleep.
KNOCKBACK = {'Drop Kick': 1, 'Tender Thrust': 1, 'Dream Bubble': 1,
             'Bone Breaker': 2, 'Iron Chariot': 2, 'Vulcan Burst': 3}

# Inside a block but known to belong elsewhere (a stray copy of another
# family's move): left out of the block's kind.
SKIP = {23560: 30109}  # Formic Pheromones sits inside Garuda's block (it is the Myrmidon Princess's)

STATUS = [  # (word in the move name, status id) for moves whose effect the name gives away
    ('Slumber', 228001), ('Lullaby', 228001), ('Yawn', 228001),
    ('Silencing', 223006), ('Blinding', 223007), ('Petrify', 223004), ('Stone Gaze', 223004),
    ('Queasy', 223011), ('Poison', 223011), ('Numbing', 223005), ('Binding', 228011),
    ('Sticky Web', 228011), ('Stun', 223015),
]

def blank(n):
    return not n or n.strip() in ('', '-', 'Attack', 'Ranged Attack', 'explosion')

def snake(n):
    return re.sub(r'[^a-z0-9]+', '_', n.lower()).strip('_')

def modern_match(name):
    rows = modern.get(name)
    if not isinstance(rows, list):
        return None
    rows = [r for r in rows if r.get('Name', '').lower() == name.lower() and not r.get('IsPlayerAction')]
    return rows[0] if rows else None

# 1.0 facts from the archived 1.0 Gamer Escape / Eorzeapedia pages (2012-13):
# name -> (actionType 1 physical / 2 magic, ActionProperty, status id or 0).
# They win over the modern match and the name guess.
FIRE, ICE, WIND, EARTH, LIGHTNING, WATER, ASTRAL, UMBRAL = 5, 6, 7, 8, 9, 10, 11, 12
POISON, SLOW, STUN, SLEEP, BIND = 223011, 223003, 223015, 228001, 228011
SILENCE, AMNESIA = 223006, 223014
PAGE_1_0 = {
    'Aural Vacuum': (2, WIND, 0), 'Bone Breaker': (1, 3, 0), 'Booming Bellow': (2, LIGHTNING, STUN),
    'Cloud of Pestilence': (2, WATER, POISON), 'Corrosive Spit': (2, WATER, BIND),
    'Deadly Thrust': (1, 2, POISON), 'Digestive Ooze': (2, WATER, POISON), 'Innernova': (2, 0, 0),
    'Lullaby': (2, ASTRAL, SLEEP), 'Mine Dust': (2, 0, 0), 'Queasy Cloud': (2, WATER, POISON),
    'Slumber Spores': (2, UMBRAL, SLEEP), 'Sticky Web': (1, 0, SLOW), 'Tender Thrust': (1, 3, 0),
    'Bombardier': (1, 4, 0), 'Cermet Drill': (1, 2, 0), 'Cliff Cry': (1, 4, 0),
    'Flames of Defiance': (2, FIRE, 0), 'Frenetic Flurry': (1, 3, 0), 'Gale Switch': (2, WIND, 0),
    'Hair Ball': (1, 3, 0), 'Impish Incantations': (2, UMBRAL, 0), 'Memento Moogle': (2, UMBRAL, 0),
    'Kinetic Pulse': (2, WATER, BIND), 'Magnetic Pulse': (2, WATER, BIND), 'Mogdive': (1, 3, 0), 'Mognesia': (2, UMBRAL, SILENCE), 'Whisker Bash': (1, 1, AMNESIA), 'Moogle Eye Shot': (1, 2, 0), 'Mortal Mist': (2, WATER, 0),
    'Pom Flare': (2, UMBRAL, 0), 'Prickle': (1, 2, 0), 'Sand Breath': (2, EARTH, 0),
    'Seismic Scream': (2, EARTH, 0), 'Snort': (2, WIND, 0), 'Soil Smear': (2, EARTH, 0),
    'Sphere of Cold': (2, ICE, 0), 'Stellar Flame': (2, FIRE, 0), 'Tendril Spines': (1, 4, 0),
    'Viscous Discharge': (2, WATER, 0), 'Vorpal Roar': (1, 4, 0),
}

ASPECT = {1: 5, 2: 6, 3: 7, 4: 8, 5: 9, 6: 10}  # modern Aspect -> ActionProperty
PHYS = {'Slashing': 1, 'Piercing': 2, 'Blunt': 3, 'Shot': 4}

fam_of = {}
for lid, fam, genera, rx, named, blocks, aliases in KINDS:
    for a, b, ev, anchors in blocks:
        slot = 0
        for i in range(a, b + 1):
            n = sheet.get(str(i), [''])[0]
            if blank(n):
                continue
            slot += 1
            if SKIP.get(i) == lid:
                continue
            assert i not in fam_of, (i, fam, fam_of[i])
            fam_of[i] = (lid, fam, ev, anchors, slot, aliases)

for lid, fam, jobs, rx, blocks in JOB_LISTS:
    for a, b, ev, anchors in blocks:
        slot = 0
        for i in range(a, b + 1):
            n = sheet.get(str(i), [''])[0]
            if blank(n):
                continue
            slot += 1
            assert i not in fam_of, (i, fam)
            fam_of[i] = (lid, fam, ev, anchors, slot, [])
for lid, fam, jobs, rx, ids in SPELL_LISTS:
    for i in ids:
        assert i not in fam_of, (i, fam)
        fam_of[i] = (lid, fam, 'name', [], i - 23507, [])

# What each enemy caster spell does (lists 120/121). The generic move row
# made them all blunt hits; these follow the 1.0 player spells and the
# 1.23b client's own statuses: the elemental nukes deal magic damage of
# their element, the "II" DoTs put the client's Burn/Frost/Choke/Rasp/
# Shock/Drown on the target, the enfeebles their status, and Spikes and
# Stoneskin II are buffs on the caster. name: (actionType, property,
# status, seconds, chance, on the caster).
FI, IC, WI, EA, LI, WA, UM = 5, 6, 7, 8, 9, 10, 12
SPELL_EFFECTS = {
    'Fire II': (2, FI, 0, 0, 0, False),
    'Flare': (2, FI, 0, 0, 0, False),
    'Burn II': (4, FI, 223148, 30, 0.9, False),
    'Blizzard II': (2, IC, 0, 0, 0, False),
    'Freeze': (2, IC, 0, 0, 0, False),
    'Frost II': (4, IC, 223149, 30, 0.9, False),
    'Aero II': (2, WI, 0, 0, 0, False),
    'Tornado': (2, WI, 0, 0, 0, False),
    'Choke II': (4, WI, 223152, 30, 0.9, False),
    'Stone II': (2, EA, 0, 0, 0, False),
    'Quake': (2, EA, 0, 0, 0, False),
    'Rasp II': (4, EA, 223153, 30, 0.9, False),
    'Thunder II': (2, LI, 0, 0, 0, False),
    'Burst': (2, LI, 0, 0, 0, False),
    'Shock II': (4, LI, 223150, 30, 0.9, False),
    'Water II': (2, WA, 0, 0, 0, False),
    'Flood': (2, WA, 0, 0, 0, False),
    'Drown II': (4, WA, 223151, 30, 0.9, False),
    'Blind': (4, UM, 223007, 30, 0.9, False),
    'Sleep': (4, UM, 228001, 30, 0.9, False),
    'Silence': (4, WI, 223006, 30, 0.9, False),
    'Gravity': (4, WI, 228021, 30, 0.9, False),
    'Paralyze': (4, IC, 223005, 30, 0.9, False),
    'Slow': (4, EA, 223003, 30, 0.9, False),
    'Stygian Spikes II': (4, UM, 223118, 180, 1.0, True),
    'Shock Spikes II': (4, LI, 223132, 180, 1.0, True),
    'Stoneskin II': (4, EA, 223133, 300, 1.0, True),
}

# A second command row for a move the kind already has: it plays the same
# model motion (the bomb's two Self-destruct rows; both KO the bomb).
SAME_ANIMATION = {23628: 23033}
for i, j in SAME_ANIMATION.items():
    fam_of[i] = fam_of[i][:4] + (fam_of[j][4],) + fam_of[i][5:]

def genus_of(lid):
    return lid if lid in GENUS else 0

# damageMultiplier of magic moves: the server's monster move default (1.8x a hit,
# MONSTER_SKILL_MULTIPLIER, #835). Boss and primal moves (boss skill lists, and the
# Gargoyle/Moogle/Chimera/Cyclops kinds 107/108/110/112) are pinned at 2.5x by hand in
# server_battle_commands.sql: don't rerun this over them (see relevel.py).
MAGIC_MOVE_MULTIPLIER = 1.8
existing = set(range(23456, 23465))  # Chimera rows already in the commands data
cmd_rows, info_rows, list_rows = [], [], []
HITBOX = 3.0  # rough monster radius, yalms
stats = collections.Counter()
for k in sorted(sheet, key=int):
    i = int(k)
    n = sheet[k][0].strip()
    if blank(n):
        continue
    m = modern_match(n)
    lid, fam, ev, anchors, slot, aliases = fam_of.get(i, (0, '', '', [], 0, []))
    # ZAM sighting of this exact move on one of the family's anchor pages
    seen = [a for a in anchors if n in zam.get(str(a), {})]
    ge_names = ge.get(n, '') in aliases
    if seen:
        evidence = 'zam'
    elif ge_names:
        evidence = 'modern' if ge_arr.get(n) else 'ge'
    elif lid:
        evidence = 'block' if ev in ('zam', 'ge', 'modern') else ev
    else:
        evidence = ''
    notes = []
    if seen:
        notes.append('ZAM mob ' + ','.join(map(str, seen)))
    if ge_names:
        notes.append(('ARR-era' if ge_arr.get(n) else '1.0') + f' Gamer Escape page: family {ge[n]}')
    # shape and timing: modern data when found, else a single-target melee move
    aoe_type, aoe_range, cone, rng, cast, recast = 0, 0.0, 0.0, 5.0, 0, 10
    centered = False  # True: the AoE is drawn around the caster
    action_type, prop = 1, 3
    if m:
        ct, er = m.get('CastType', 1), float(m.get('EffectRange') or 0)
        if ct in (2, 5, 7):
            aoe_type, aoe_range = 1, er
            centered = not m.get('Range')
        elif ct == 3:
            aoe_type, aoe_range, cone, centered = 2, er, 0.5, True
        elif ct == 4:
            aoe_type, aoe_range, centered = 3, er, True
        if m.get('Range'):
            # modern reach starts at the hitbox edge; keep at least melee reach
            rng = max(5.0, float(m['Range']))
        if centered and aoe_range:
            # modern AoE radii start at the caster's hitbox edge too; the 1.0
            # server measures from the monster's center, so add its size
            aoe_range += HITBOX
        cast = int(m.get('Cast100ms') or 0) * 100
        recast = max(1, int(m.get('Recast100ms') or 100) // 10)
        at = (m.get('AttackType') or {}).get('fields', {}).get('Name', '')
        asp = m.get('Aspect', 0)
        if at in PHYS:
            action_type, prop = 1, PHYS[at]
        elif asp in ASPECT:
            action_type, prop = 2, ASPECT[asp]
        elif at == 'Magic':
            action_type, prop = 2, 0
        notes.append(f'modern Action {m["row_id"]}')
        stats['modern'] += 1
    status = next((s for w, s in STATUS if w.lower() in n.lower()), 0)
    if status and n not in PAGE_1_0:
        notes.append('status from the move name')
    if n in PAGE_1_0:
        action_type, prop, status = PAGE_1_0[n]
        notes.append('type, element and status from its 1.0 page')
    spell = SPELL_EFFECTS.get(n) if lid in (120, 121) else None
    on_self = False
    status_secs, status_chance = (15, 1.0) if status else (0, 0.0)
    if spell:
        action_type, prop, status, status_secs, status_chance, on_self = spell
        if on_self:
            aoe_type, aoe_range, cone, centered = 0, 0.0, 0.0, False
        notes.append('effect from the 1.0 player spell and the client status')
    if i not in existing:
        anim = (19 << 24) | (slot << 12)
        is_ranged = 1 if rng > 5 else 0
        # Caster-centered moves aim at the monster itself, like the
        # Chimera rows (mainTarget 31, aoeTarget self); the rest aim at its
        # enemy, like player weaponskills (mainTarget 768, aoeTarget target).
        main_target = 31 if centered else 768
        valid_target = 17152
        if on_self:
            # a buff on the caster itself (SELF | SELF_ONLY)
            main_target, valid_target = 3, 3
        cmd_rows.append((i, snake(n), 0, 1, 0, main_target, valid_target, aoe_type, aoe_range, 0.0, cone, 0.0, 1 if centered else 0,
                         100, 1, 0, 0, rng, 0, 0, 10, 2, status, status_secs, status_chance,
                         11 if cast else 0, cast, recast, 0, 0, 19, 0, slot, 3, anim, 0, 0, 0, 3, 0.0, 30301,
                         2, action_type, prop, is_ranged, 0, -1, 0.0, -1, 0.0,
                         # magic moves scale off the monster's hit too (no 1.0 potency data)
                         MAGIC_MOVE_MULTIPLIER if action_type == 2 else 0.0))
    if n in KNOCKBACK:
        notes.append(f'knockback {KNOCKBACK[n]} (1.0 page)')
    info_rows.append([i, n, genus_of(lid), lid, fam, evidence, slot, m['row_id'] if m else 0, KNOCKBACK.get(n, 0), notes])
    if lid:
        list_rows.append([lid, i, 1, '', evidence])
        stats['listed'] += 1
    stats['moves'] += 1

def lit(v):
    if isinstance(v, str):
        return "'" + v.replace("'", "''") + "'"
    if isinstance(v, float):
        return repr(v)
    return str(v)

MODE = "SET SESSION sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT,STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO,NO_ENGINE_SUBSTITUTION';\n"

def table_file(name, cols, rows, note):
    out = [f'-- {name}: game data, {len(rows)} rows. Reloaded whole when this file changes.\n', f'-- {note}\n', MODE,
           f'DELETE FROM `{name}`;\n']
    if rows:
        out.append(f'INSERT INTO `{name}` (' + ', '.join(f'`{c}`' for c in cols) + ') VALUES\n')
        out.append(',\n'.join('(' + ', '.join(lit(v) for v in r) + ')' for r in rows) + ';\n')
    return ''.join(out)

# player weaponskill lists (see PLAYER_WS_LISTS)
for l in open(f'{REPO}/common/sql/data/server_battle_commands.sql'):
    if not l.startswith('('):
        continue
    f = [x.strip() for x in l.strip().rstrip(',;').strip('()').split(',')]
    if len(f) < 42:
        continue
    cid, cname, cjob, clvl, main, ctype = int(f[0]), f[1].strip("'"), int(f[2]), int(f[3]), int(f[5]), int(f[41])
    for lid, fam, jobs, rx, job in PLAYER_WS_LISTS:
        if cjob == job and ctype == 2 and main & 0x100:
            disp = ' '.join(w if w in ('of', 'the') else w.capitalize() for w in cname.split('_'))
            info_rows.append([cid, disp, 0, lid, fam, 'class', 0, 0, 0, ['player weaponskill']])
            list_rows.append([lid, cid, clvl, 'class', 'class'])
            stats['player_ws'] += 1
for lid, moves in HAND_LISTS.items():
    for mid, ev in moves:
        list_rows.append([lid, mid, 1, '', ev])
for boss, fams in BOSS_SHARES.items():
    for r in [r for r in list_rows if r[0] in fams]:
        list_rows.append([boss, r[1], 1, '', r[4]])
listed = {r[0] for r in list_rows}
# pools -> lists (kinds.assign_pools)
pool_list, pool_spells = assign_pools(REPO, listed, stats)

# levels: spawn level range of the pools using each list
span = spawn_spans(REPO, pool_list, pool_spells)

def modern_level(n):
    lv = []
    for u in cgw.get(n, {}).get('users', []):
        if not u['duty']:
            lv += [int(x) for x in re.findall(r'\d+', u['level'])[:1]]
    return min(lv) if lv else 0

# Class move and spell lists: the 1.0 class learn level of the same
# action (the 1.23b player row, else an archived 1.0 page's "Level
# Learned"); a "II" spell takes its base spell's level.
ge_levels = json.load(open('ge_levels.json')) if os.path.exists('ge_levels.json') else {}
player_lvl = {}
for l in open(f'{REPO}/common/sql/data/server_battle_commands.sql'):
    mo = re.match(r"\((\d+), '([a-z0-9_]+)', (\d+), (\d+),", l)
    if mo and mo.group(3) != '0':
        player_lvl.setdefault(mo.group(2), int(mo.group(4)))
def class_level(n):
    if snake(n) in player_lvl:
        return player_lvl[snake(n)]
    if n in ge_levels:
        return ge_levels[n]
    base = re.sub(r' II$', '', n)
    if base != n and snake(base) in player_lvl:
        return player_lvl[snake(base)]
    return 0
level_lists(list_rows, span,
            lambda r: modern_level(sheet[str(r[1])][0].strip()),
            lambda r: class_level(sheet[str(r[1])][0].strip()),
            stats)
level_of = {r[1]: (r[2], r[3]) for r in list_rows}
for r in info_rows:
    if r[0] in level_of and level_of[r[0]][1]:
        lv, src = level_of[r[0]]
        r[9].append(f'unlocks at level {lv} ({src})')
    r[9] = "; ".join(r[9])

open(f'{REPO}/common/sql/data/server_battlenpc_skill_info.sql', 'w').write(table_file(
    'server_battlenpc_skill_info',
    ['skillId', 'displayName', 'genusId', 'skillListId', 'family', 'evidence', 'slot', 'modernActionId', 'knockback', 'notes'], info_rows,
    'Monster moves (1.23b command sheet 23011-23645): kind, list, evidence (zam / ge / modern / block / name / empty = unassigned), modern match. Built by tools/monster_skills.'))
open(f'{REPO}/common/sql/data/server_battlenpc_skill_list.sql', 'w').write(table_file(
    'server_battlenpc_skill_list', ['skillListId', 'skillId', 'minLevel', 'levelSource', 'evidence'], list_rows,
    'One list per monster kind (skillListId = genusId, 101+ for kinds with no genus, poolId for a named boss); minLevel gates each move.'))

# commands: append monster rows after the existing data, keeping the file's own rows
cpath = f'{REPO}/common/sql/data/server_battle_commands.sql'
src = open(cpath).read()
src = re.sub(r'\n-- monster moves \(generated.*', '', src, flags=re.S)
header = src.split('\n')[3]  # the INSERT column list line
assert header.startswith('INSERT INTO `server_battle_commands`'), header
src = src.rstrip() + '\n'
src += '\n-- monster moves (generated by tools/monster_skills; 1.0 names, shape/timing from modern data where found)\n'
src += header + '\n' + ',\n'.join('(' + ', '.join(lit(v) for v in r) + ')' for r in cmd_rows) + ';\n'
open(cpath, 'w').write(src)

# pools: point each at its list
changed = write_pools(REPO, pool_list, pool_spells)
print(dict(stats), 'commands', len(cmd_rows), 'lists', len(listed),
      'pools with a list', sum(1 for v in pool_list.values() if v),
      'pools with spells', sum(1 for v in pool_spells.values() if v), 'pools changed', changed)
