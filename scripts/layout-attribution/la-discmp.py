#!/usr/bin/env python3
"""usage: la-discmp.py BASE_BIN TIP_BIN OUT.json.gz [--renames FILE]

Step 1 (changed code): per-function normalized disassembly diff of two release binaries (the harness links the
whole runtime statically, so the binary is the release lib). See la_common.py for the normalization.
Statuses of a normalized name whose body multiset differs:
  changed    in both, strict bodies differ (imm_only: loose bodies equal, i.e. only constants differ)
  only-base  gone in tip (inlined everywhere now, removed or renamed)
  only-tip   new in tip (newly out-of-line, added or renamed)
  renamed    an only-base/only-tip pair whose strict body multisets are identical (not a code change)
OUT keeps, for every differing name, both sides' strict bodies (for la-fndiff.py), and the direct call graph
(union of both sides) of every function, for la-verdict.py's uninstrumented-callee closure.
"""
import sys, os, argparse
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from la_common import disassemble, load_renames, save_json

ap = argparse.ArgumentParser(); ap.add_argument('base'); ap.add_argument('tip'); ap.add_argument('out')
ap.add_argument('--renames'); a = ap.parse_args()
ren = load_renames(a.renames)
b, _ = disassemble(a.base, ren); t, _ = disassemble(a.tip, ren)
diff = {}
for n in sorted(set(b) | set(t)):
    x, y = b.get(n), t.get(n)
    if x and y:
        if x['strict'] != y['strict']:
            diff[n] = {'status': 'changed', 'imm_only': x['loose'] == y['loose']}
    elif x:
        diff[n] = {'status': 'only-base'}
    else:
        diff[n] = {'status': 'only-tip'}
# pair renames by identical strict body multisets
ob = {}
for n, d in diff.items():
    if d['status'] == 'only-base':
        ob.setdefault(tuple(b[n]['strict']), []).append(n)
for n, d in diff.items():
    if d['status'] == 'only-tip':
        k = tuple(t[n]['strict'])
        if ob.get(k):
            m = ob[k].pop(0); d['status'] = 'renamed'; d['from'] = m; diff[m]['status'] = 'renamed'; diff[m]['to'] = n
for n, d in diff.items():
    for side, src in (('base', b), ('tip', t)):
        if n in src:
            d[side] = {'ninsn': src[n]['ninsn'], 'strict': src[n]['strict'], 'callees': sorted(src[n]['callees']),
                       'mangled': src[n]['mangled']}
keep = {n for n, d in diff.items() if d['status'] != 'renamed'}
_, bb = disassemble(a.base, ren, keep_bodies=keep.__contains__)
_, tb = disassemble(a.tip, ren, keep_bodies=keep.__contains__)
for n in keep:
    if n in bb: diff[n]['base']['bodies'] = bb[n]
    if n in tb: diff[n]['tip']['bodies'] = tb[n]
graph = {}
for src in (b, t):
    for n, e in src.items():
        graph.setdefault(n, set()).update(e['callees'])
mangled = {}
for src in (b, t):
    for n, e in src.items():
        for m in e['mangled']:
            mangled[m] = n
save_json(a.out, {'base': a.base, 'tip': a.tip, 'renames': a.renames, 'nfunc_base': len(b), 'nfunc_tip': len(t),
                  'diff': diff, 'graph': graph, 'mangled': mangled})
c = {}
for d in diff.values():
    k = d['status'] + ('(imm-only)' if d.get('imm_only') else '')
    c[k] = c.get(k, 0) + 1
print(f'{len(b)} base / {len(t)} tip functions; differing names: {c}')
