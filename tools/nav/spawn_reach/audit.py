#!/usr/bin/env python3
"""audit.py REPO OUT.csv: open-world spawn rows standing > 8 yalms above the lowest floor at x/z (#658)."""
import csv, re, sys
from pathlib import Path
REPO = Path(sys.argv[1])
sys.path.insert(0, str(REPO / "tools/terrain"))
import xivterrain

def rows(name):
    t = (REPO / "common/sql/data" / name).read_text()
    for m in re.finditer(r"^\((.*)\),?;?$", t, re.M):
        yield [v.strip().strip("'") for v in re.split(r",(?=(?:[^']*'[^']*')*[^']*$)", m.group(1))]

groups = {int(r[0]): r for r in rows("server_battlenpc_groups.sql")}
spawns = [r for r in rows("server_battlenpc_spawn_locations.sql")]
T = xivterrain.Terrain()
out = csv.writer(open(sys.argv[2], "w"))
out.writerow(["bnpcId", "name", "groupId", "poolId", "zoneId", "x", "y", "z", "floors"])
n = flagged = 0
for r in sorted(spawns, key=lambda r: int(groups.get(int(r[2]), [0] * 16)[15] or 0)):
    g = groups.get(int(r[2]))
    if g is None or g[13] != "":
        continue
    zone = int(g[15]); x, y, z = float(r[3]), float(r[4]), float(r[5])
    fl = T.floors(zone, x, z)
    if not fl:
        continue
    n += 1
    if y - fl[0] > 8:
        flagged += 1
        out.writerow([r[0], r[1], r[2], g[1], zone, x, y, z, " ".join(f"{f:.1f}" for f in fl)])
print(f"checked {n}, flagged {flagged}")
