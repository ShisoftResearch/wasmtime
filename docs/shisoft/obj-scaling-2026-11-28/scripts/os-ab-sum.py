#!/usr/bin/env python3
"""os-ab-sum.py <dir> <base> <work>: per (variant, case) ns/call, work vs base: median of per-round paired ratios with a
95% bootstrap CI over rounds (rounds alternate the tree order)."""
import glob, json, math, os, random, statistics, sys
random.seed(1128)
d = {}
bad = 0
for f in glob.glob(os.path.join(sys.argv[1], '*.json')):
    tree, variant, rest = os.path.basename(f)[:-5].split('-', 2)
    case, rnd = rest.rsplit('-', 1)
    try:
        j = json.load(open(f))
    except Exception:
        bad += 1; continue
    if not j.get('ok'):
        bad += 1; continue
    d.setdefault((variant, case), {}).setdefault(tree, {})[int(rnd)] = j['read']['read_elapsed_ns'] / j['args']['calls']
base, work = sys.argv[2], sys.argv[3]
print(f'failed or unreadable runs: {bad}')
print(f"{'variant':7} {'case':18} {'n':>2} {'base ns':>10} {'work ns':>10} {'delta':>7}  95% CI")
worst = 0
for key in sorted(d):
    b, w = d[key].get(base, {}), d[key].get(work, {})
    rounds = sorted(set(b) & set(w))
    if not rounds: continue
    r = [w[i] / b[i] for i in rounds]
    g = lambda xs: math.exp(sum(map(math.log, xs)) / len(xs))
    m = g(r)
    bs = sorted(g([random.choice(r) for _ in r]) for _ in range(4000))
    lo, hi = bs[100], bs[3899]
    worst = max(worst, 100 * (m - 1))
    print(f"{key[0]:7} {key[1]:18} {len(rounds):2} {statistics.median(b.values()):10.0f} {statistics.median(w.values()):10.0f} {100*(m-1):+6.1f}%  [{100*(lo-1):+5.1f}, {100*(hi-1):+5.1f}]")
print(f'worst point estimate: {worst:+.1f}%')
