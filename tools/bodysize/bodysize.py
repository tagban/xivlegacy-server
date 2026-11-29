#!/usr/bin/env python3
"""Body radius per monster model, from the bounding boxes in the 1.23b client's own model files.

Prints the Rust table in map-server/src/battle/body_size.rs. Nothing from the game is stored in this
repository, only the radii worked out here.

    python3 tools/bodysize/bodysize.py "/path/to/FINAL FANTASY XIV 1.23b" > /tmp/table.rs

A monster's appearance `base` is 10000 + N for the model folder client/chara/mon/mNNN. Each mesh in a
model file (equ/e001/*_mdl/*) carries an `AABB` chunk: min x, y, z then max x, y, z, big-endian
floats, in yalms, with the model's center at the origin. The union of a model's boxes is its body;
the radius is the smaller of its half-width (x) and half-depth (z), so a player standing against
the body anywhere around it is within that distance of its edge.
"""
import glob
import os
import re
import struct
import sys

AABB = re.compile(rb"AABB\x00\x00\x00\x00\x00\x00\x00\x28")


def model_box(folder):
    lo, hi, n = [1e9] * 3, [-1e9] * 3, 0
    for path in sorted(glob.glob(os.path.join(folder, "equ", "e001", "*_mdl", "*"))):
        with open(path, "rb") as f:
            data = f.read()
        for m in AABB.finditer(data):
            v = struct.unpack(">6f", data[m.start() + 16 : m.start() + 40])
            if any(abs(x) > 100 for x in v):
                continue
            n += 1
            for i in range(3):
                lo[i] = min(lo[i], v[i])
                hi[i] = max(hi[i], v[3 + i])
    return (lo, hi) if n else None


def main():
    root = os.path.join(sys.argv[1], "client", "chara", "mon")
    rows = []
    for name in sorted(os.listdir(root)):
        if not re.fullmatch(r"m\d{3}", name):
            continue
        box = model_box(os.path.join(root, name))
        if box is None:
            continue
        lo, hi = box
        radius = min((hi[0] - lo[0]) / 2, (hi[2] - lo[2]) / 2)
        radius = round(radius, 1)
        if radius > 0:
            rows.append((10000 + int(name[1:]), radius))
    print("pub(crate) const MONSTER_BODY_RADIUS: &[(u32, f32)] = &[")
    for base, radius in rows:
        print(f"    ({base}, {radius:.1f}),")
    print("];")


if __name__ == "__main__":
    main()
