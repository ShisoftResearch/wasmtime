#!/usr/bin/env python3
"""usage: df-ab-table.py MATRIX : one row per (variant, case), one "vs base" column per tree (from df-ab-mat.py output),
the worst case per tree and whether every case is within +3%."""
import sys
trees, rows = [], []
for sec in open(sys.argv[1]).read().split("\n## ")[1:]:
    lines = sec.splitlines(); name = lines[0].split(" (")[0]; vals = {}
    for l in lines[2:]:
        p = l.split()
        if len(p) >= 3 and p[2].endswith("%"):
            vals[p[0]] = float(p[2].rstrip("%"))
            if p[0] not in trees: trees.append(p[0])
    rows.append((name, vals))
print(f"{'case':28}" + "".join(f"{t:>9}" for t in trees[1:]))
for name, vals in rows: print(f"{name:28}" + "".join(f"{vals.get(t, float('nan')):+8.1f}%" for t in trees[1:]))
print(f"{'worst':28}" + "".join(f"{max(v.get(t, -99) for _, v in rows):+8.1f}%" for t in trees[1:]))
print(f"{'all 14 within 3%':28}" + "".join(f"{('yes' if max(v.get(t, -99) for _, v in rows) < 3.0 else 'NO'):>9}" for t in trees[1:]))
