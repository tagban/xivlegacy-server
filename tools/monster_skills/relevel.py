"""Point the pools at their move lists and redo the level gates, from the
repo's own SQL: no fetched inputs needed (see README, "Pools added later").

The moves, their lists and their evidence stay as gen.py wrote them. This
redoes only the steps that depend on today's pools and spawn groups:
- each pool's skillListId / spellListId (kinds.assign_pools);
- the `spawn` gates, spread again from the lists' current spawn levels;
- the `modern` gates, clamped into the new spawn range (the ARR level
  itself is not kept in the repo, so a level gen.py clamped stays clamped);
- `class` and `boss` gates are kept.
Then kinds.level_lists opens each list's lowest guessed gate at the lowest
level its members spawn when nothing else is usable there.

    python3 tools/monster_skills/relevel.py <repo>
"""
import collections, re, sys
from kinds import *

REPO = sys.argv[1]
D = f'{REPO}/common/sql/data/'
LIST_RE = re.compile(r"^\((\d+), (\d+), (\d+), '(\w*)', '(\w*)'\)([,;])$", re.M)

lpath = D + 'server_battlenpc_skill_list.sql'
ltext = open(lpath).read()
list_rows = [[int(m[1]), int(m[2]), int(m[3]), m[4], m[5]] for m in LIST_RE.finditer(ltext)]
stored = {(r[0], r[1]): (r[2], r[3]) for r in list_rows}
before = {k: v for k, v in stored.items()}
listed = {r[0] for r in list_rows}

stats = collections.Counter()
pool_list, pool_spells = assign_pools(REPO, listed, stats)
# Pools that already have a list keep it: many were set by hand for a
# fight after gen.py last ran (bosses, beastman camps, dungeon crews), and
# gen.py's rules would undo them. Only pools with no move list and no
# spell list take what the rules give them.
for mo in POOL_RE.finditer(open(D + 'server_battlenpc_pools.sql').read()):
    pid, spells, skills = int(mo.group(2)), int(mo.group(7)), int(mo.group(8))
    if spells or skills or pid in PINNED:
        pool_spells[pid], pool_list[pid] = spells, skills
    elif pool_list[pid] or pool_spells[pid]:
        stats['pools_given_a_list'] += 1
span = spawn_spans(REPO, pool_list, pool_spells)

def kept(source):  # the level a row already has from this source
    def level(r):
        lv, src = stored[(r[0], r[1])]
        return lv if src == source else 0
    return level
level_lists(list_rows, span, kept('modern'), kept('class'), stats)

# skill_list: rewrite each row in place (same order, same count)
after = {(r[0], r[1]): (r[2], r[3]) for r in list_rows}
def fix_list(m):
    lv, src = after[(int(m[1]), int(m[2]))]
    return f"({m[1]}, {m[2]}, {lv}, '{src}', '{m[5]}'){m[6]}"
open(lpath, 'w').write(LIST_RE.sub(fix_list, ltext))

# skill_info notes: "unlocks at level N (source)" of the move's own list
ipath = D + 'server_battlenpc_skill_info.sql'
INFO_RE = re.compile(r"^(\((\d+), '(?:[^']|'')*', \d+, (\d+), .*?)unlocks at level \d+ \((\w+)\)", re.M)
def fix_info(m):
    key = (int(m[3]), int(m[2]))
    if key not in after:
        return m[0]
    lv, src = after[key]
    return f'{m[1]}unlocks at level {lv} ({src})'
info = INFO_RE.sub(fix_info, open(ipath).read())
open(ipath, 'w').write(info)

changed_pools = write_pools(REPO, pool_list, pool_spells)
changed_gates = sum(1 for k in after if after[k] != before[k])
print(dict(stats), 'pools changed', changed_pools, 'gates changed', changed_gates)
