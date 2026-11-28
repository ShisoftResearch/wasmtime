#!/usr/bin/env python3
"""usage: df-ab-mat.py TREES(comma list; first = base, second = its byte copy) RUN_DIR... : per (variant, case) median
ns/call of every tree over the pooled runs of all RUN_DIRs, its delta vs the base ("vs base", with a bootstrap 95% CI of
the median ratio), and the step delta vs the previous tree in the list (A/A copy skipped; "step")."""
import json, sys, glob, os, statistics, collections, random
trees = sys.argv[1].split(','); d = collections.defaultdict(list); bad = collections.Counter()
for rd in sys.argv[2:]:
    for f in glob.glob(os.path.join(rd, '*.json')):
        tree, variant, rest = os.path.basename(f).split('-', 2); case = rest.rsplit('-', 1)[0]
        try: j = json.load(open(f))
        except Exception: bad[(tree, variant, case)] += 1; continue
        if not j.get('ok'): bad[(tree, variant, case)] += 1; continue
        d[(variant, case, tree)].append(j['read']['read_elapsed_ns'] / j['args']['calls'])
rnd = random.Random(1)
def ci(a, b, n=1000):
    rs = sorted(statistics.median(rnd.choices(b, k=len(b))) / statistics.median(rnd.choices(a, k=len(a))) for _ in range(n))
    return 100 * (rs[int(.025 * n)] - 1), 100 * (rs[int(.975 * n)] - 1)
print('failed or unreadable runs:', dict(bad) if bad else 0)
chain = [trees[0]] + trees[2:]
for (variant, case) in sorted({(v, c) for v, c, _ in d}):
    base = d[(variant, case, trees[0])]
    if not base: continue
    mb = statistics.median(base)
    print(f'\n## {variant} {case} (n per tree: {len(base)})')
    print(f"{'tree':12} {'median':>10} {'vs base':>8} {'95% CI':>16} {'step':>7} {'step CI':>16}")
    prev = None
    for t in trees:
        w = d[(variant, case, t)]
        if not w: print(f'{t:12} (no runs)'); continue
        mw = statistics.median(w); lo, hi = ci(base, w)
        s = ''
        if t in chain and prev is not None and d[(variant, case, prev)]:
            p = d[(variant, case, prev)]; mp = statistics.median(p); slo, shi = ci(p, w)
            s = f'{100*(mw-mp)/mp:+6.1f}% [{slo:+5.1f},{shi:+5.1f}]'
        print(f'{t:12} {mw:10.0f} {100*(mw-mb)/mb:+7.1f}% [{lo:+5.1f},{hi:+5.1f}] {s}')
        if t in chain: prev = t
