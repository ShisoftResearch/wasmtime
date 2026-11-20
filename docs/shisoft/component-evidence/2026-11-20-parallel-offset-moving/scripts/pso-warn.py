#!/usr/bin/env python3
"""Compare warning sets (message @ file, line:col stripped) between two check-log dirs."""
import re, sys, glob, os
def warns(path):
    out = set(); lines = open(path, errors='replace').read().splitlines()
    for i, l in enumerate(lines):
        m = re.match(r'^(warning|error)(\[[A-Z0-9]+\])?: (.*)', l)
        if not m or 'generated' in l and 'warning' in l and '(lib' in l: continue
        loc = next((re.sub(r':\d+:\d+$', '', x.split('--> ',1)[1].strip()) for x in lines[i+1:i+4] if '--> ' in x), '')
        if loc: out.add(f"{m.group(1)}: {m.group(3)} @ {loc}")
    return out
base, new = sys.argv[1], sys.argv[2]
for f in sorted(glob.glob(os.path.join(base, '*.log'))):
    n = os.path.basename(f); b = warns(f); w = warns(os.path.join(new, n))
    print(f"{n}: base={len(b)} new={len(w)} added={len(w-b)} removed={len(b-w)}")
    for x in sorted(w - b): print("  + " + x)
    for x in sorted(b - w): print("  - " + x)
