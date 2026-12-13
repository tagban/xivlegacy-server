#!/usr/bin/env python3
"""apply.py REPO FLAGGED.csv RESULT.csv [RESULT.csv...]: write move/shift results into server_battlenpc_spawn_locations.sql.
A "manual" row goes 1.5 yalms beside the nearest row of its group that is reachable (kept, moved,
shifted, or never flagged). Prints a summary per zone."""
import csv, math, re, sys, collections
from pathlib import Path
REPO = Path(sys.argv[1]); P = REPO / "common/sql/data/server_battlenpc_spawn_locations.sql"
text = P.read_text()
res = {}
for f in sys.argv[3:]:
    for l in csv.reader(open(f)):
        res[l[0]] = l
flagged = {r["bnpcId"] for r in csv.DictReader(open(sys.argv[2]))}
pat = re.compile(r"^\((\d+), '([^']*)', (\d+), ([-\d.]+), ([-\d.]+), ([-\d.]+), ([-\d.]+)\)", re.M)
rows = {m.group(1): m for m in pat.finditer(text)}
bygroup = collections.defaultdict(list)
for bid, m in rows.items():
    bygroup[m.group(3)].append(bid)
new = {}
for bid, l in res.items():
    kind = l[3]
    m = rows[bid]
    if kind == "move":
        new[bid] = (float(m.group(4)), float(l[5]), float(m.group(6)))
    elif kind == "shift":
        new[bid] = (float(l[7]), float(l[5]), float(l[8]))
for bid, l in res.items():
    if l[3] != "manual":
        continue
    m = rows[bid]; x, z = float(m.group(4)), float(m.group(6))
    ok = [b for b in bygroup[m.group(3)] if b != bid and (b not in flagged or res.get(b, [0]*4)[3] in ("keep", "move", "shift"))]
    if not ok:
        print("no reachable mate for", bid); continue
    def pos(b):
        return new.get(b) or (float(rows[b].group(4)), float(rows[b].group(5)), float(rows[b].group(6)))
    b = min(ok, key=lambda b: math.hypot(pos(b)[0] - x, pos(b)[2] - z))
    bx, by, bz = pos(b); a = math.atan2(z - bz, x - bx)
    new[bid] = (bx + 1.5 * math.cos(a), by, bz + 1.5 * math.sin(a))
def fmt(v):
    s = f"{v:.3f}".rstrip("0"); return s + "0" if s.endswith(".") else s
out = text
for bid, (x, y, z) in new.items():
    m = rows[bid]
    old = m.group(0)
    rep = f"({bid}, '{m.group(2)}', {m.group(3)}, {fmt(x)}, {fmt(y)}, {fmt(z)}, {m.group(7)})"
    out = out.replace(old, rep, 1)
P.write_text(out)
c = collections.Counter(l[3] for l in res.values())
print(dict(c), "rows written:", len(new))
