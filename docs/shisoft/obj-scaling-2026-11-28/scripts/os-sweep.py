#!/usr/bin/env python3
"""os-sweep.py <runs-dir> <base-tag> <new-tag> [json-out]: summarise the alternating worker sweep.

Per run (T-<tag>-<cell>-w<W>-r<R>.log): aggregate throughput = W * 1e9 / max over workers of
wall_ns_per_commit (all workers start at a barrier and run the same number of commits), and the
mean commit latency (mean over workers). Paired %: per rep, new vs base of the same cell/W (adjacent
runs), geometric mean over reps, 95% bootstrap CI over reps. Scaling: median throughput at 16 / at 1
workers per build, 95% bootstrap CI resampling the reps of each point.
"""
import glob, json, math, os, random, re, statistics, sys

random.seed(20261128)
runs, base, new = sys.argv[1], sys.argv[2], sys.argv[3]
pat = re.compile(r'T-(?P<tag>[^-]+)-(?P<cell>[a-z]+\.[a-z]+\.[a-z]+)-w(?P<w>\d+)-r(?P<r>\d+)\.log$')
data = {}  # (tag, cell, w) -> {rep: (thr, lat)}
# REPS=a-b: only those repetitions (the attribution sweeps use 101..).
REPS = None
if os.environ.get('REPS'):
    lo, hi = map(int, os.environ['REPS'].split('-'))
    REPS = set(range(lo, hi + 1))
bad = []
for path in glob.glob(os.path.join(runs, 'T-*.log')):
    m = pat.search(path)
    if not m:
        continue
    if REPS and int(m['r']) not in REPS:
        continue
    rows = [json.loads(l.split('COSTJSON ', 1)[1]) for l in open(path) if 'COSTJSON ' in l]
    w = int(m['w'])
    if len(rows) != w:
        bad.append(os.path.basename(path)); continue
    thr = w * 1e9 / max(r['wall_ns_per_commit'] for r in rows)
    lat = sum(r['mean_ns'] for r in rows) / w / 1e3
    data.setdefault((m['tag'], m['cell'], w), {})[int(m['r'])] = (thr, lat)

B = 4000
def boot(values, stat):
    if len(values) < 2:
        return (float('nan'), float('nan'))
    xs = sorted(stat([random.choice(values) for _ in values]) for _ in range(B))
    return xs[int(0.025 * B)], xs[int(0.975 * B) - 1]
def gmean(xs):
    return math.exp(sum(math.log(x) for x in xs) / len(xs))

cells = sorted({c for _, c, _ in data})
workers = sorted({w for _, _, w in data})
out = {'bad_runs': bad, 'cells': {}}
print(f'bad runs: {bad}')
for cell in cells:
    print(f'\n== {cell}')
    print(f'  {"W":>3} {"n":>2} {"base thr/s":>11} {"new thr/s":>11} {"base lat":>9} {"new lat":>9} {"paired thr %":>14} {"95% CI":>17}')
    cd = out['cells'].setdefault(cell, {'points': {}, 'scaling': {}})
    for w in workers:
        b = data.get((base, cell, w), {}); n = data.get((new, cell, w), {})
        reps = sorted(set(b) & set(n))
        if not reps:
            continue
        ratios = [n[r][0] / b[r][0] for r in reps]
        g = gmean(ratios)
        lo, hi = boot(ratios, gmean)
        mb = statistics.median(b[r][0] for r in reps); mn = statistics.median(n[r][0] for r in reps)
        lb = statistics.median(b[r][1] for r in reps); ln = statistics.median(n[r][1] for r in reps)
        print(f'  {w:3d} {len(reps):2d} {mb:11.0f} {mn:11.0f} {lb:9.1f} {ln:9.1f} {100*(g-1):+13.1f}% [{100*(lo-1):+6.1f}, {100*(hi-1):+6.1f}]')
        cd['points'][w] = {'n': len(reps), 'base_thr': mb, 'new_thr': mn, 'base_lat_us': lb, 'new_lat_us': ln,
                           'paired_pct': 100 * (g - 1), 'ci': [100 * (lo - 1), 100 * (hi - 1)]}
    for tag, label in ((base, 'base'), (new, 'new')):
        one = [v[0] for v in data.get((tag, cell, 1), {}).values()]
        top = max((w for (t, c, w) in data if t == tag and c == cell), default=None)
        many = [v[0] for v in data.get((tag, cell, top), {}).values()] if top else []
        if not one or not many:
            continue
        s = statistics.median(many) / statistics.median(one)
        xs = sorted(statistics.median([random.choice(many) for _ in many]) /
                    statistics.median([random.choice(one) for _ in one]) for _ in range(B))
        lo, hi = xs[int(0.025 * B)], xs[int(0.975 * B) - 1]
        line = ' '.join(f'{w}:{statistics.median(v[0] for v in data[(tag, cell, w)].values()) / statistics.median(one):.2f}'
                        for w in workers if (tag, cell, w) in data)
        print(f'  scaling {label}: 1->{top} {s:.2f}x [{lo:.2f}, {hi:.2f}]   ({line})')
        cd['scaling'][label] = {'top': top, 'x': s, 'ci': [lo, hi], 'curve': line}
if len(sys.argv) > 4:
    json.dump(out, open(sys.argv[4], 'w'), indent=1)
