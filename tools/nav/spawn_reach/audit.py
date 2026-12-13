#!/usr/bin/env python3
"""audit.py REPO OUT.csv: open-world spawn rows standing > 8 yalms above the lowest floor at x/z (#658)."""
import csv, json, re, sys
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
# zones.json: a zone's layouts and offsets (server = layout + offset). Dungeon and city layouts
# are not in server coordinates; a zone not listed falls back to its own layout as is.
TABLE = json.loads((REPO / "tools/nav/zones.json").read_text())


def floors(zone, x, z):
    spec = TABLE["zones"].get(str(zone))
    if spec is None:
        return T.floors(zone, x, z)
    out = []
    for name in spec["layouts"]:
        ox, oy, oz = TABLE["layouts"].get(name, {}).get("offset", [0.0, 0.0, 0.0])
        area = T.area(name)
        if area is not None:
            out += [f + oy for f in area.floors(x - ox, z - oz)]
    return sorted(out)

out = csv.writer(open(sys.argv[2], "w"))
out.writerow(["bnpcId", "name", "groupId", "poolId", "zoneId", "x", "y", "z", "floors"])
n = flagged = 0
for r in sorted(spawns, key=lambda r: int(groups.get(int(r[2]), [0] * 16)[15] or 0)):
    g = groups.get(int(r[2]))
    if g is None or g[13] != "":
        continue
    zone = int(g[15]); x, y, z = float(r[3]), float(r[4]), float(r[5])
    fl = floors(zone, x, z)
    if not fl:
        continue
    n += 1
    if y - fl[0] > 8:
        flagged += 1
        out.writerow([r[0], r[1], r[2], g[1], zone, x, y, z, " ".join(f"{f:.1f}" for f in fl)])
print(f"checked {n}, flagged {flagged}")
