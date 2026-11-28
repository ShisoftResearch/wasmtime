#!/usr/bin/env python3
"""usage: la-stats.py --base TREE --tip TREE [--aa TREE] [--out stats.json] RUNDIR...

Step 4 statistics over la-run.py outputs (ns per measured call = read_elapsed_ns / calls; failed runs dropped).
Per (variant, case):
  s0     the unshuffled (default) link: median tip / median base - 1, bootstrap CI over reps (indicative only
         with few reps). Reproduces the
         shift as the ordinary A/B saw it (same commits, compiler and linker; other build path).
  rand   Stabilizer-style: per tree, the mean over the random layouts (seeds >= 1) of each layout's median over
         its reps; tip/base - 1 with a bootstrap 95% CI over layouts.
  spread base's own layout noise over the random seeds: (max/min - 1) and the CV of the per-layout medians.
  aa     (with --aa, a second build of base) the same rand statistic for aa vs base: the protocol's A/A.
Percentages throughout.
"""
import argparse, collections, glob, json, os, random, statistics

ap = argparse.ArgumentParser(); ap.add_argument('dirs', nargs='+'); ap.add_argument('--base', required=True)
ap.add_argument('--tip', required=True); ap.add_argument('--aa'); ap.add_argument('--out')
ap.add_argument('--boot', type=int, default=4000); a = ap.parse_args()
d = collections.defaultdict(lambda: collections.defaultdict(list)); bad = collections.Counter()
for rd in a.dirs:
    for f in glob.glob(os.path.join(rd, '*.json')):
        t, v, c, s, r = os.path.basename(f)[:-5].split('__')
        try:
            j = json.load(open(f))
        except Exception:
            bad[(t, v, c)] += 1; continue
        if not j.get('ok'):
            bad[(t, v, c)] += 1; continue
        d[(t, v, c)][int(s[1:])].append(j['read']['read_elapsed_ns'] / j['args']['calls'])
rnd = random.Random(7)


def q(xs):
    xs = sorted(xs); n = len(xs)
    return 100 * xs[int(.025 * n)], 100 * xs[min(n - 1, int(.975 * n))]


def rand_stat(bs, ts):
    """bs, ts: {seed: [ns...]} for seeds >= 1."""
    bk = [k for k in bs if k >= 1]; tk = [k for k in ts if k >= 1]
    if len(bk) < 2 or len(tk) < 2:
        return None
    mb = statistics.mean(statistics.median(bs[k]) for k in bk); mt = statistics.mean(statistics.median(ts[k]) for k in tk)
    # Resample layouts (each contributes its median over reps). Resampling the reps too (n=3) makes medians of
    # repeated outlier runs and inflates the CI tails; the reps' noise is already inside each layout's median.
    mbs = [statistics.median(bs[k]) for k in bk]; mts = [statistics.median(ts[k]) for k in tk]
    boots = []
    for _ in range(a.boot):
        boots.append(statistics.mean(rnd.choices(mts, k=len(mts))) / statistics.mean(rnd.choices(mbs, k=len(mbs))) - 1)
    lo, hi = q(boots)
    return {'pct': 100 * (mt / mb - 1), 'lo': lo, 'hi': hi, 'n_layouts': [len(bk), len(tk)],
            'n_runs': [sum(len(bs[k]) for k in bk), sum(len(ts[k]) for k in tk)], 'mean_ns': [mb, mt]}


def s0_stat(b, t):
    if not b or not t:
        return None
    boots = [statistics.median(rnd.choices(t, k=len(t))) / statistics.median(rnd.choices(b, k=len(b))) - 1 for _ in range(a.boot)]
    lo, hi = q(boots)
    return {'pct': 100 * (statistics.median(t) / statistics.median(b) - 1), 'lo': lo, 'hi': hi, 'n': [len(b), len(t)]}


res = {}
for (v, c) in sorted({(v, c) for t, v, c in d}):
    B = d.get((a.base, v, c)); T = d.get((a.tip, v, c))
    if not B or not T:
        continue
    meds = [statistics.median(B[k]) for k in B if k >= 1]
    e = {'s0': s0_stat(B.get(0), T.get(0)), 'rand': rand_stat(B, T),
         'spread': {'maxmin': 100 * (max(meds) / min(meds) - 1), 'cv': 100 * statistics.pstdev(meds) / statistics.mean(meds),
                    'n': len(meds)} if len(meds) >= 2 else None,
         'per_seed_base': {k: statistics.median(B[k]) for k in sorted(B)}, 'per_seed_tip': {k: statistics.median(T[k]) for k in sorted(T)}}
    if a.aa and d.get((a.aa, v, c)):
        e['aa'] = rand_stat(B, d[(a.aa, v, c)]); e['aa_s0'] = s0_stat(B.get(0), d[(a.aa, v, c)].get(0))
    res[f'{v} {c}'] = e
f = lambda x: '-' if not x else f"{x['pct']:+.1f} [{x['lo']:+.1f}, {x['hi']:+.1f}]"
print('failed or unreadable runs:', dict(bad) if bad else 0)
print(f"| case | default link (s0) | randomized mean (seeds>=1) | base layout spread max/min, CV | A/A randomized |")
print('| --- | --- | --- | --- | --- |')
for k, e in res.items():
    sp = e['spread']; sps = f"{sp['maxmin']:.1f}%, {sp['cv']:.1f}% (n={sp['n']})" if sp else '-'
    print(f"| {k} | {f(e['s0'])} | {f(e['rand'])} | {sps} | {f(e.get('aa'))} |")
if a.out:
    json.dump({'base': a.base, 'tip': a.tip, 'aa': a.aa, 'dirs': a.dirs, 'bad': {'/'.join(k): n for k, n in bad.items()},
               'cases': res}, open(a.out, 'w'), indent=1)
