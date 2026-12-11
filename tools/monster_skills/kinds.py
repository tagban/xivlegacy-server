"""Monster kinds, class lists, the pool -> list assignment and the level
gates, shared by gen.py (the full build from the fetched inputs) and
relevel.py (pool lists and level gates only, from the repo's own SQL).
"""
import collections, re
# Monster kinds: one model family each, so its moves share animation slots.
# (list id, family, genera whose pools use it, pool-name regex, named pool
#  ids, blocks of (first id, last id, block evidence, ZAM anchor pages),
#  names a Gamer Escape page may use for it)
# List id = the genus id where the kind is a genus, 101+ for kinds that are
# not, and the pool id for a named boss's own list.
# block evidence: zam = ZAM page shows a move of the block on that family;
#   ge = an archived 1.0 Gamer Escape page names the family for one of the
#   block's moves; modern = only an ARR-era page does; name = the names.
KINDS = [
    (12, 'Rodent', [12], r'squirrel|marmot|rat\b|dormouse|lemming|chinchilla', [], [(23011, 23012, 'ge', [])], ['Rodent']),
    (39, 'Yarzon', [], r'yarzon', [], [(23138, 23140, 'zam', [2105501])], ['Yarzon']),
    (42, 'Dodo', [42], '', [], [(23013, 23020, 'zam', [2102001, 2202003])], ['Dodo']),
    (31, 'Basilisk', [31], '', [], [(23021, 23027, 'ge', []), (23105, 23106, 'name', [])], ['Basilisk', 'Peiste']),
    (32, 'Raptor', [32], '', [], [(23028, 23031, 'zam', [2100203]), (23101, 23104, 'zam', [2100205])], ['Raptor']),
    (64, 'Bomb', [64], '', [], [(23032, 23036, 'zam', [2101605, 2101602]), (23628, 23628, 'modern', [])], ['Bomb']),
    (20, 'Jellyfish', [20], '', [], [(23037, 23040, 'ge', [])], ['Aurelia', 'Jellyfish']),
    (60, 'Ogre', [60], '', [], [(23041, 23046, 'ge', [])], ['Ogre', 'Dhara']),
    (43, 'Bat', [43], '', [], [(23047, 23049, 'name', [2204102, 2104101])], ['Bat']),
    (36, 'Chigoe', [36], '', [], [(23050, 23051, 'zam', [2105603])], ['Chigoe']),
    (101, 'Snurble', [], r'porcupine|snurble', [], [(23069, 23072, 'ge', [])], ['Snurble']),
    (11, 'Mole', [11], '', [], [(23052, 23056, 'zam', [2105703])], ['Mole']),
    (45, 'Puk', [45], '', [], [(23057, 23059, 'zam', [2100101, 2100109])], ['Puk']),
    (17, 'Orobon', [17], '', [], [(23060, 23062, 'zam', [2104501, 2104506])], ['Orobon']),
    (37, 'Gnat', [37], '', [], [(23063, 23068, 'modern', [])], ['Gnat']),
    (4, 'Opo-opo', [4], '', [], [(23073, 23076, 'zam', [2100502, 2200405])], ['Opo-Opo', 'Opo-opo']),
    (2, 'Antelope', [2], '', [], [(23078, 23079, 'modern', [])], ['Antelope']),
    (44, 'Hippogryph', [44], '', [], [(23080, 23083, 'ge', [])], ['Hippogryph']),
    (38, 'Beetle', [38], '', [], [(23084, 23085, 'zam', [2103901, 2103902, 2103904])], ['Beetle']),
    (15, 'Flytrap', [15], '', [], [(23086, 23089, 'zam', [2102705])], ['Landtrap', 'Flytrap']),
    (1, 'Aldgoat', [1], '', [], [(23090, 23092, 'zam', [2102301, 2102303, 2102305])], ['Aldgoat']),
    (51, 'Ahriman', [51], '', [], [(23093, 23095, 'ge', [])], ['Ahriman']),
    (5, 'Coeurl', [5], '', [], [(23096, 23097, 'name', [])], ['Coeurl']),
    (21, 'Slug', [21], '', [], [(23098, 23100, 'zam', [2104201])], ['Slug']),
    (49, 'Coblyn', [49], '', [], [(23113, 23114, 'zam', [2102101, 2102109])], ['Coblyn']),
    (52, 'Imp', [52], '', [], [(23115, 23119, 'zam', [2202601, 2202603])], ['Imp']),
    (50, 'Spriggan', [50], '', [], [(23121, 23125, 'ge', []), (23168, 23177, 'ge', [])], ['Spriggan']),
    (46, 'Ghost', [46], '', [], [(23127, 23130, 'zam', [2204305])], ['Ghost', 'Bogy']),
    (22, 'Crab', [22], '', [], [(23132, 23135, 'zam', [2107614])], ['Crab', 'Megalocrab']),
    (3, 'Wolf', [], r'wolf|hound|watchdog|mongrel', [], [(23141, 23145, 'zam', [2101401, 2101321])], ['Wolf']),
    (13, 'Cactuar', [13], '', [], [(23146, 23150, 'zam', [2100910, 2100901])], ['Cactuar']),
    (102, 'Elemental', [54, 55, 56, 57, 58, 59], '', [], [(23151, 23153, 'name', []), (23178, 23182, 'name', [])], ['Elemental']),
    (9, 'Boar', [9], '', [], [(23154, 23157, 'ge', [])], ['Boar']),
    (19, 'Salamander', [19], '', [], [(23158, 23159, 'zam', [2101317]), (23160, 23165, 'ge', [])], ['Salamander']),
    (27, 'Kobold', [27], r'kobold', [], [(23183, 23187, 'ge', []), (23394, 23398, 'ge', [])], ['Kobold']),
    (28, 'Sylph', [28], '', [], [(23189, 23190, 'name', [])], ['Sylph']),
    (24, 'Ixal', [24], r'ixal', [], [(23192, 23196, 'modern', [])], ['Ixal']),
    (23, "Amalj'aa", [23], r"amalj|ahzabb", [], [(23198, 23206, 'zam', [2206523])], ["Amalj'aa"]),
    (40, 'Apkallu', [40], '', [], [(23207, 23209, 'zam', [2102901])], ['Apkallu']),
    (6, 'Goobbue', [6], '', [], [(23210, 23215, 'zam', [2103301])], ['Goobbue']),
    (104, 'Garlean', [], r"^imperial|^elite |magitek transmitter", [], [(23223, 23224, 'modern', [])], ['Magitek Armor']),
    (105, 'Magitek Vanguard', [], r'magitek vanguard', [], [(23565, 23567, 'ge', [])], ['Vanguard']),
    (33, 'Ant', [33], '', [], [(23226, 23229, 'name', [])], ['Ant', 'Antling']),
    (106, 'Fomor', [], '', [], [(23230, 23232, 'ge', [])], ['Fomor']),
    (41, 'Vulture', [41], '', [], [(23233, 23237, 'zam', [2101204, 2101205])], ['Vulture']),
    (7, 'Sheep', [7], '', [], [(23238, 23240, 'zam', [2106011])], ['Ram', 'Sheep']),
    (48, 'Wight', [48], r'wight|skeleton|magicked_bones|hellsbound|purgatory', [], [(23244, 23247, 'zam', [2101903, 2201901])], ['Wight', 'Skeleton']),
    (14, 'Funguar', [14], '', [], [(23250, 23256, 'zam', [2105901, 2105903, 2105915])], ['Funguar']),
    (34, 'Swarm', [34], '', [], [(23257, 23257, 'zam', [2105302, 2105301, 2105202])], ['Swarm']),
    (53, 'Wisp', [53], '', [], [(23258, 23261, 'zam', [2105801, 2105803])], ['Firefly', 'Wisp']),
    (18, 'Gigantoad', [18], '', [], [(23262, 23269, 'name', [])], ['Gigantoad', 'Toad']),
    (30, 'Drake', [30], '', [], [(23270, 23278, 'ge', [])], ['Drake']),
    (16, 'Morbol', [16], '', [], [(23281, 23286, 'zam', [2101001])], ['Morbol']),
    (35, 'Diremite', [35], r"diremite|miteling|banemite|cell mite|bastard mite|horde mite|widow's suitor", [], [(23288, 23294, 'ge', [])], ['Diremite']),
    (8, 'Buffalo', [8], '', [], [(23296, 23299, 'modern', [])], ['Buffalo']),
    (63, 'Flan', [63], '', [], [(23306, 23308, 'name', [])], ['Flan', 'Pudding']),
    (26, 'Goblin', [26], '', [], [(23311, 23315, 'name', [2110301])], ['Goblin']),
    (25, 'Qiqirn', [25], '', [], [(23318, 23324, 'name', [])], ['Qiqirn']),
    (107, 'Gargoyle', [], '', [], [(23350, 23354, 'modern', [])], ['Gargoyle']),
    (103, 'Golem', [], r'golem', [], [(23385, 23393, 'modern', []), (23638, 23641, 'modern', [])], ['Golem']),
    (108, 'Moogle', [], r'moogle|mog', [], [(23410, 23424, 'ge', []), (23451, 23453, 'ge', [])], ['Moogle']),
    (109, 'Treant', [], r'treant|great oak', [], [(23438, 23450, 'ge', []), (23642, 23643, 'modern', [])], ['Treant']),
    (110, 'Chimera', [], r'chimera', [], [(23456, 23464, 'modern', [])], ['Chimera', 'Chimera Genus']),
    (111, 'Bahamut', [], '', [], [(23596, 23596, 'name', []), (23617, 23626, 'name', [])], []),
    (112, 'Cyclops', [], r'cyclops', [], [(23476, 23482, 'modern', []), (23629, 23630, 'name', [])], ['Cyclops']),
    (30100, 'Ifrit', [], '', [30100], [(23361, 23376, 'modern', []), (23408, 23409, 'name', []), (23577, 23583, 'modern', []), (23592, 23595, 'modern', [])], ['Primal']),
    (30109, 'Garuda', [], '', [30109], [(23537, 23559, 'modern', []), (23568, 23573, 'modern', [])], ['Primal']),
    (30115, 'Nael van Darnus', [], '', [30115], [(23603, 23615, 'name', []), (23627, 23627, 'name', []), (23631, 23631, 'name', [])], []),
    # Dungeon bosses: each its own list, holding the unplaced moves its
    # dungeon's data points to; BOSS_SHARES adds its family's moves.
    (30043, 'Antares', [], '', [30043], [], []),
    (30044, 'Sargas', [], '', [30044], [], []),
    (30045, 'Shaula', [], '', [30045], [], []),
    (30046, 'Batraal', [], '', [30046], [(23355, 23357, 'name', []), (23587, 23588, 'name', []), (23590, 23591, 'name', []), (23302, 23302, 'name', [])], []),
    (30047, 'All-seeing Eye', [], '', [30047], [], []),
    (30048, 'Soulgazer', [], '', [30048], [], []),
    (30049, 'Coincounter', [], '', [30049], [(23340, 23342, 'name', [])], []),
    (30050, "Miser's Mistress", [], '', [30050], [(23343, 23343, 'name', []), (23347, 23348, 'name', [])], []),
    (30051, 'Myrmidon Princess', [], '', [30051], [(23560, 23560, 'name', [])], []),
    (30052, 'Chimera', [], '', [30052], [], []),
]
# A boss list also takes these family lists' moves (the family keeps them).
BOSS_SHARES = {
    30043: [35], 30044: [35], 30045: [35],   # Toto-Rak's diremites
    30046: [107], 30047: [51], 30048: [51],  # Dzemael: Gargoyle, Ahriman
    30049: [112], 30050: [16],               # Aurum Vale: Cyclops, Morbol
    30051: [33], 30052: [110],               # Cutter's Cry: Ant, Chimera
}
BOSS_LISTS = {k[0] for k in KINDS if k[4]}
# Pools whose move and spell lists were set by hand (quest enemies picked
# for a scene): the generator keeps whatever their rows say.
PINNED = {30133, 30134, 30135, 30136, 30227, 30228}  # Man406's Imperials (Garlean list 104); Gla306's tourney bout (no moves)
# Thornmarch's court (Sum6m0): each moogle has its own list, its signature
# move plus Mogdive (1.0 Gamer Escape move pages: "only used by <moogle>",
# Mogdive "used by all moogles"); the Healer and Nuker models also cast.
# The king takes up a fallen moogle's move and opens with Memento Moogle
# (scripts/lua/content/SimpleContentThornmarch.lua).
HAND_LISTS = {
    31616: [(23410, 'block'), (23414, 'ge'), (23415, 'block')],  # Tanker: Whisker Bash
    31617: [(23411, 'block'), (23413, 'block'), (23414, 'ge')],  # Attacker: 100 Needles
    31618: [(23414, 'ge'), (23420, 'block')],                    # Sniper: Moogle Eye Shot
    31619: [(23414, 'ge'), (23417, 'block')],                    # Healer: Moogle-Go-Round
    31620: [(23414, 'ge'), (23421, 'ge')],                       # Nuker: Pom Flare
    31621: [(23414, 'ge'), (23422, 'ge')],                       # Buffer: Maximoogle
    31622: [(23414, 'ge'), (23423, 'ge')],                       # Debuffer: Mognesia
    31623: [(23412, 'block'), (23414, 'ge')],                    # Good King Moggle Mog XII
}
PINNED |= set(HAND_LISTS)  # their rows hold the list and the Healer/Nuker spells
BOSS_LISTS |= set(HAND_LISTS)
# Class move lists for human and beastman enemies with no kind list,
# matched by the pool's currentJob or its name: (list id, family, jobs,
# pool-name regex, blocks). The client keeps these copies of player class
# actions with the monster moves.
JOB_LISTS = [
    (122, 'Enemy pugilist', {2, 15}, r'brawler|pugilist|widargelt', [(23486, 23488, 'name', [])]),
    (123, 'Enemy marauder', {4, 17}, r'cleaver|marauder|axeman', [(23484, 23485, 'name', []), (23489, 23491, 'name', [])]),
    (124, 'Enemy lancer', {8, 19}, r'spearman|pikeman|lancer', [(23492, 23496, 'name', [])]),
]
# Spell lists (pool spellListId) for casters, matched the same way. The
# client's monster spell block 23508-23534 holds the "II" tier of the 1.0
# thaumaturge and conjurer spells.
THM_SPELLS = [23508, 23509, 23510, 23511, 23512, 23513, 23520, 23521, 23522, 23526, 23527, 23530, 23531, 23532, 23534, 23584]
CNJ_SPELLS = [23514, 23515, 23516, 23517, 23518, 23519, 23523, 23524, 23525, 23528, 23529, 23533]
SPELL_LISTS = [
    (120, 'Enemy thaumaturge', {22, 26}, r'divinator|stargazer|signifer|thunder_mage|zombie mage|transfigurator', THM_SPELLS),
    (121, 'Enemy conjurer', {23, 24}, r'medicus|soilseer|bedesman|shaman', CNJ_SPELLS),
]

# Class lists with no monster copies in the client (gladiator, archer):
# the enemy uses the player weaponskills of that class (enemy-targeted
# weaponskill rows of server_battle_commands), at the 1.0 learn level.
PLAYER_WS_LISTS = [
    (125, 'Enemy gladiator', {3, 16}, r'gladiator', 3),
    (126, 'Enemy archer', {7, 18}, r'archer|bowman', 7),
]

# Enemies with no class and no kind list (bandits, assassins...): the
# class of the weapon their model holds (gamedata_actor_appearance
# mainHand >> 20, the weapon model family; matched against pools whose
# class is known: 56 hand-to-hand, 76/77 sword, 141 axe, 161 spear,
# 201 bow, 296/331 thaumaturge scepter, 316 conjurer staff).
WEAPON_LISTS = {56: 122, 76: 125, 77: 125, 141: 123, 161: 124, 201: 126}
WEAPON_SPELLS = {296: 120, 331: 120, 316: 121}

def main_hands(repo):
    """Appearance id -> main-hand weapon model family (mainHand >> 20)."""
    main_hand = {}
    for l in open(f'{repo}/common/sql/data/gamedata_actor_appearance.sql'):
        if l.startswith('('):
            f = l.strip().rstrip(',;').strip('()').split(', ')
            main_hand[int(f[0])] = int(f[20]) >> 20
    return main_hand

# pools -> lists: a named boss's own list first, then a kind whose name
# pattern matches the pool, then a class list, then a kind that covers the
# pool's genus; enemies with none of those take their weapon's class.
POOL_RE = re.compile(r"^(\((\d+), (\d+), '((?:[^']|'')*)', (\d+), (\d+), .*, )(\d+), (\d+)\)([,;])$", re.M)
def list_for(pool, name, genus, job):
    name = name.replace("''", "'")
    for lid, fam, genera, rx, named, blocks, aliases in KINDS:
        if pool in named:
            return lid
    for lid, fam, genera, rx, named, blocks, aliases in KINDS:
        if rx and re.search(rx, name, re.I):
            return lid
    for lid, fam, jobs, rx, blocks in JOB_LISTS:
        if job in jobs or re.search(rx, name, re.I):
            return lid
    for lid, fam, jobs, rx, cls in PLAYER_WS_LISTS:
        if job in jobs or re.search(rx, name, re.I):
            return lid
    for lid, fam, genera, rx, named, blocks, aliases in KINDS:
        if genus in genera and not rx:
            return lid
    for lid, fam, genera, rx, named, blocks, aliases in KINDS:
        if genus in genera:  # genus covered, but the name pattern is the gate
            return 0
    return 0
def spell_list_for(name, job):
    name = name.replace("''", "'")
    for lid, fam, jobs, rx, ids in SPELL_LISTS:
        if job in jobs or re.search(rx, name, re.I):
            return lid
    return 0

def assign_pools(repo, listed, stats):
    """Each pool's (move list, spell list); `listed` = list ids that exist."""
    main_hand = main_hands(repo)
    ppath = f'{repo}/common/sql/data/server_battlenpc_pools.sql'
    pool_list, pool_spells = {}, {}
    for mo in POOL_RE.finditer(open(ppath).read()):
        pid, job = int(mo.group(2)), int(mo.group(6))
        lid = list_for(pid, mo.group(4), int(mo.group(5)), job)
        spells = spell_list_for(mo.group(4), job)
        if not lid and not spells and job == 0:
            weapon = main_hand.get(int(mo.group(3)), 0)
            lid, spells = WEAPON_LISTS.get(weapon, 0), WEAPON_SPELLS.get(weapon, 0)
            if lid or spells:
                stats['by_weapon'] += 1
        pool_list[pid] = lid if lid in listed else 0
        pool_spells[pid] = spells
        if pid in PINNED:  # lists set by hand: keep them
            pool_spells[pid], pool_list[pid] = int(mo.group(7)), int(mo.group(8))
    return pool_list, pool_spells

def write_pools(repo, pool_list, pool_spells):
    """Point each pool row at its lists; returns how many rows changed."""
    ppath = f'{repo}/common/sql/data/server_battlenpc_pools.sql'
    changed = 0
    def fix(mo):
        nonlocal changed
        pid = int(mo.group(2))
        spell, skill = str(pool_spells.get(pid, 0)), str(pool_list.get(pid, 0))
        if (mo.group(7), mo.group(8)) != (spell, skill):
            changed += 1
        return mo.group(1) + spell + ', ' + skill + ')' + mo.group(9)
    p = POOL_RE.sub(fix, open(ppath).read())
    open(ppath, 'w').write(p)
    return changed

def spawn_spans(repo, pool_list, pool_spells):
    """List id -> [lowest, highest] spawn level of the groups using it."""
    span = collections.defaultdict(lambda: [999, 0])
    for l in open(f'{repo}/common/sql/data/server_battlenpc_groups.sql'):
        mo = re.match(r"\((\d+), (\d+), '(?:[^']|'')*', (\d+), (\d+),", l)
        if not mo:
            continue
        for lid in (pool_list.get(int(mo.group(2))), pool_spells.get(int(mo.group(2)))):
            if lid:
                sp = span[lid]
                sp[0] = min(sp[0], int(mo.group(3)))
                sp[1] = max(sp[1], int(mo.group(4)))
    return span

SPREAD = 40  # at most this many levels from a kind's first move to its last
CLASS_LISTS = {j[0] for j in JOB_LISTS} | {j[0] for j in SPELL_LISTS}

def level_lists(list_rows, span, modern_level, class_level, stats):
    """Set minLevel / levelSource of each [list, skill, minLevel, source,
    evidence] row (see the README's Levels section). modern_level(row) and
    class_level(row) return a level, or 0 when there is none."""
    by_list = collections.defaultdict(list)
    for r in list_rows:
        by_list[r[0]].append(r)
    for lid, rows in by_list.items():
        rows.sort(key=lambda r: r[1])
        if lid in BOSS_LISTS:
            for r in rows:
                r[2], r[3] = 1, 'boss'
            continue
        if lid in {w[0] for w in PLAYER_WS_LISTS}:
            continue  # learn levels already set
        if lid not in span:
            continue  # no pools use it yet: level 1, no source
        lo, hi = span[lid]
        hi = min(hi, lo + SPREAD)
        for k, r in enumerate(rows):
            r[2], r[3] = lo + (k * (hi - lo)) // len(rows), 'spawn'
            mlv = modern_level(r)
            if mlv:
                r[2], r[3] = max(lo, min(hi, mlv)), 'modern'
    # Class move and spell lists: the 1.0 class learn level of the same
    # action (see gen.py's class_level).
    for r in list_rows:
        if r[0] in CLASS_LISTS:
            clv = class_level(r)
            if clv:
                r[2], r[3] = clv, 'class'
    # A list's members must have a move at the lowest level they spawn:
    # the spread starts at that level, but a modern level can sit above it
    # and leave only guessed (spawn) gates higher still. Then the lowest
    # guessed gate opens at the lowest spawn level. Evidence (modern,
    # class, boss) is left alone.
    for lid, rows in by_list.items():
        if lid not in span or lid in BOSS_LISTS:
            continue
        lo = span[lid][0]
        if any(r[2] <= lo for r in rows):
            continue
        guessed = [r for r in rows if r[3] == 'spawn']
        if guessed:
            r = min(guessed, key=lambda r: (r[2], r[1]))
            r[2] = lo
            stats['opened_at_spawn'] += 1
