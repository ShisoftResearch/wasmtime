#!/usr/bin/env python3
"""usage: la-verdict.py --dis DISCMP.json.gz[,VARIANT=...] --stats STATS.json --covdir DIR --base B --tip T
                     [--jit JITCMP.json ...] [--cases "offset alias,mvcc array_scalar"] [--json OUT]

Per-case verdict of the layout-attribution protocol (docs/shisoft/2026-11-28-layout-attribution.md).
--dis takes one la-discmp.py output per variant: `offset=PATH,mvcc=PATH` (a bare PATH applies to every variant).
--covdir holds la-hot.py outputs named <tree>-<variant>-<case>.hot.json for base and tip.
--jit takes la-jitcmp.py outputs named by variant (`offset=PATH,...`).
Executed changed code of a case:
  hot      changed release functions whose name is hot in base or tip coverage (runs inside the measured calls)
  maybe    changed functions with no coverage counters at all (std generics, drop glue, shims), reachable by direct
           calls from a hot function through uninstrumented functions only (conservative: cold paths included)
  jit      the guest functions of the case (and the shared trampolines) whose normalized code differs
Verdict (R = randomized tip/base CI, lo..hi in %):
  layout (a+b)        no executed changed code, and R includes 0 or lies within +-1%
  layout (a)          no executed changed code, but R excludes 0 by more than 1%: the shift comes from something
                      that is not code on the path (data/heap placement); flagged in the note
  layout (b)          executed code differs, R includes 0 or lies within +-1%, and R's upper bound <= +3%
  abstraction cost    executed code differs and R's lower bound > +1% (name the functions: la-fndiff.py)
  abstraction gain    executed code differs and R's upper bound < -1%
  unresolved          anything else (e.g. R wider than the 3% bar, or a 0..1% lower bound with a larger upper)
"""
import argparse, json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from la_common import load_json, coarse

ap = argparse.ArgumentParser(); ap.add_argument('--dis', required=True); ap.add_argument('--stats', required=True)
ap.add_argument('--covdir', required=True); ap.add_argument('--base', required=True); ap.add_argument('--tip', required=True)
ap.add_argument('--jit', default=''); ap.add_argument('--cases'); ap.add_argument('--json'); ap.add_argument('--show', type=int, default=6)
a = ap.parse_args()


def per_variant(spec):
    m = {}
    for item in filter(None, spec.split(',')):
        if '=' in item:
            k, v = item.split('=', 1); m[k] = v
        else:
            m['*'] = item
    return m


DIS = per_variant(a.dis); JIT = per_variant(a.jit); cache = {}


def get(path):
    if path not in cache:
        cache[path] = load_json(path)
    return cache[path]


S = json.load(open(a.stats))['cases']
cases = [c.strip() for c in a.cases.split(',')] if a.cases else list(S)
rows = []
for key in cases:
    v, c = key.split()
    dis = get(DIS.get(v, DIS.get('*')))
    diff = {n: d for n, d in dis['diff'].items() if d['status'] != 'renamed'}
    rank = {'cold': 0, 'process': 1, 'hot': 2}; fine, crs = {}, {}; covok = []
    for t in (a.base, a.tip):
        p = os.path.join(a.covdir, f'{t}-{v}-{c}.hot.json')
        if not os.path.exists(p):
            continue
        covok.append(t); h = get(p)
        for src, dst in ((h.get('fine', {}), fine), (h['names'], crs)):
            for n, k in src.items():
                if rank[k] >= rank.get(dst.get(n, 'cold'), 0):
                    dst[n] = k
    G = dis['graph']; K = {}
    # class of a release name: exact normalized name if coverage has it, else its coarse key (None: uninstrumented)
    cls = lambda n: K[n] if n in K else K.setdefault(n, fine.get(n) or crs.get(coarse(n)))
    hot = {'hot'}; proc = {'process'}; instr = {'hot', 'process', 'cold'}
    # uninstrumented closure from hot functions (release names; coverage keys are mangling-independent)
    stack = [n for n in G if cls(n) in hot]; seen = set(stack); maybe = set()
    while stack:
        n = stack.pop()
        for m in G.get(n, ()):
            if m in seen or cls(m) in instr:
                continue
            seen.add(m); stack.append(m)
            if m in diff:
                maybe.add(m)
    on = sorted(n for n in diff if cls(n) in hot)
    procd = sorted(n for n in diff if cls(n) in proc and cls(n) not in hot)
    jit = []
    if v in JIT or '*' in JIT:
        jj = get(JIT.get(v, JIT.get('*')))
        jit = jj['cases'].get(c, {}).get('changed', [])
    code = bool(on or maybe or jit)
    st = S.get(key, {}); R = st.get('rand')
    if R is None or not covok:
        verdict = 'unresolved (missing evidence)'
    else:
        lo, hi = R['lo'], R['hi']
        b = (lo <= 0 <= hi) or (lo >= -1 and hi <= 1)
        if not code:
            verdict = 'layout (a+b)' if b else 'layout (a)'
        elif b and hi <= 3:
            verdict = 'layout (b)'
        elif lo > 1:
            verdict = 'abstraction cost'
        elif hi < -1:
            verdict = 'abstraction gain'
        else:
            verdict = 'unresolved'
    imm = sorted(n for n in on if diff[n].get('imm_only'))
    rows.append({'case': key, 'verdict': verdict, 'changed_total': len(diff), 'changed_hot': on, 'changed_hot_imm_only': imm, 'changed_maybe': sorted(maybe),
                 'changed_process_only': procd, 'jit_changed': jit, 'coverage': covok, 'stats': st})
f = lambda x: '-' if not x else f"{x['pct']:+.1f} [{x['lo']:+.1f}, {x['hi']:+.1f}]"
print(f'base {a.base}, tip {a.tip}\n')
print('| case | changed fns (all) | executed changed (hot / maybe) | JIT changed | default link | randomized tip/base | base layout spread | verdict |')
print('| --- | --- | --- | --- | --- | --- | --- | --- |')
for r in rows:
    sp = r['stats'].get('spread'); sps = f"{sp['maxmin']:.1f}% (CV {sp['cv']:.1f}%)" if sp else '-'
    print(f"| {r['case']} | {r['changed_total']} | {len(r['changed_hot'])} / {len(r['changed_maybe'])} | {len(r['jit_changed'])} | "
          f"{f(r['stats'].get('s0'))} | {f(r['stats'].get('rand'))} | {sps} | **{r['verdict']}** |")
for r in rows:
    if r['changed_hot'] or r['changed_maybe'] or r['jit_changed']:
        print(f"\n{r['case']}:")
        imm = set(r['changed_hot_imm_only'])
        print(f"  {len(r['changed_hot'])} hot changed, {len(imm)} of them imm-only (only constants differ)")
        for n in r['changed_hot'][:a.show]: print(f"  hot{'(imm)' if n in imm else '     '} {n[:200]}")
        if len(r['changed_hot']) > a.show: print(f"  ... {len(r['changed_hot']) - a.show} more hot")
        for n in r['changed_maybe'][:a.show]: print(f'  maybe {n[:200]}')
        for n in r['jit_changed'][:a.show]: print(f'  jit   {n}')
if a.json:
    json.dump(rows, open(a.json, 'w'), indent=1)
