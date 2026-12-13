#!/usr/bin/env python3
"""reach.py REPO IN.csv OUT.csv [--zones Z,Z] [--tag] [--start ZONE:X,Y,Z]: for each flagged spawn row, plan a walk from
the zone's nearest aetheryte to the row's own height. Reached: keep. Else try each lower floor under
x/z (high to low) and move the row onto the first one a walk reaches. (#658)"""
import csv, math, re, sys, time, json
from pathlib import Path
REPO = Path(sys.argv[1]); sys.path.insert(0, str(REPO / "tools/nav")); sys.path.insert(0, str(REPO / "tools/terrain"))
import nav
args = sys.argv[4:]
zones = set(args[args.index("--zones") + 1].split(",")) if "--zones" in args else None
only_tag = "--tag" in args
# --start ZONE:X,Y,Z (repeatable): where walks in that zone start, for zones with no aetheryte
# (dungeons: their entrance)
starts = {}
for i, a in enumerate(args):
    if a == "--start":
        z, xyz = args[i + 1].split(":")
        starts[int(z)] = tuple(float(v) for v in xyz.split(","))
aeth = {}
for m in re.finditer(r"^\(\d+, \d+, '([^']*aetheryte[^']*)', (\d+), '', \d+, ([-\d.]+), ([-\d.]+), ([-\d.]+)",
                     (REPO / "common/sql/data/server_spawn_locations.sql").read_text(), re.M):
    aeth.setdefault(int(m.group(2)), []).append((m.group(1), float(m.group(3)), float(m.group(4)), float(m.group(5))))
table = json.loads((REPO / "tools/nav/zones.json").read_text())
rows = [r for r in csv.DictReader(open(sys.argv[2]))
        if (zones is None or r["zoneId"] in zones) and (not only_tag or r.get("tag"))]
out = open(sys.argv[3], "a"); w = csv.writer(out)
done = set()
try:
    for l in csv.reader(open(sys.argv[3])):
        done.add(l[0])
except FileNotFoundError:
    pass
worlds = {}
def nav_floors(world, x, z):
    out = []
    for name, area, (ox, oy, oz) in world.layouts:
        out += [f + oy for f in area.floors(x - ox, z - oz)]
    return sorted(set(round(f, 2) for f in out))
def reach(world, start, goal):
    try:
        world.plan(start, goal, near=2.0)
        return True, ""
    except nav.NoPath as e:
        return False, f"nopath gap {e.gap:.1f}" if e.gap is not None else "nopath"
    except (RuntimeError, SystemExit) as e:
        return False, str(e)[:60]
for r in sorted(rows, key=lambda r: (r["zoneId"], r["groupId"])):
    if r["bnpcId"] in done:
        continue
    zone = int(r["zoneId"]); x, y, z = float(r["x"]), float(r["y"]), float(r["z"])
    if str(zone) not in table["zones"] or (zone not in aeth and zone not in starts):
        w.writerow([r["bnpcId"], r["groupId"], zone, "skip", "no zone or aetheryte", "", ""]); out.flush(); continue
    if zone not in worlds:
        for k in list(worlds):
            worlds.pop(k)
        worlds[zone] = nav.World(zone)
    world = worlds[zone]
    if zone in starts:
        name, start = "start", starts[zone]
    else:
        name, ax, ay, az = min(aeth[zone], key=lambda a: math.hypot(a[1] - x, a[3] - z))
        start = (ax + 4.0, ay, az + 4.0)
    t0 = time.time()
    ok, why = reach(world, start, (x, y, z))
    if ok:
        w.writerow([r["bnpcId"], r["groupId"], zone, "keep", name, y, f"{time.time()-t0:.0f}s"])
    else:
        floors = [float(f) for f in r["floors"].split()]
        new = None
        for f in sorted((f for f in floors if f < y - 1.5), reverse=True):
            ok2, _ = reach(world, start, (x, f, z))
            if ok2:
                new = f; break
        nx, nz = x, z
        if new is None:
            # nothing reachable under it: the nearest reachable floor around it, ring by ring
            for rad in range(2, 42, 2):
                cands = []
                for k in range(24):
                    a = 2 * math.pi * k / 24
                    cx, cz = x + rad * math.cos(a), z + rad * math.sin(a)
                    for f in nav_floors(world, cx, cz):
                        cands.append((abs(f - y), cx, f, cz))
                for _, cx, f, cz in sorted(cands)[:6]:
                    if reach(world, start, (cx, f, cz))[0]:
                        new, nx, nz = f, cx, cz; break
                if new is not None:
                    break
        kind = "move" if new is not None and (nx, nz) == (x, z) else "shift" if new is not None else "manual"
        w.writerow([r["bnpcId"], r["groupId"], zone, kind, name,
                    f"{new:.2f}" if new is not None else "", f"{why}; {time.time()-t0:.0f}s", f"{nx:.2f}", f"{nz:.2f}"])
    out.flush()
