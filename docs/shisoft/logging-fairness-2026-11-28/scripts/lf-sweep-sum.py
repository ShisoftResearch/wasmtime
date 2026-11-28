#!/usr/bin/env python3
"""lf-sweep-sum.py <sweep-dir>: per tag/cell/workers, the per-rep mean commit latency (mean over workers):
median, min..max, mean +- 95% t-interval; then tip vs main per cell/workers (ratio of medians)."""
import json, os, re, statistics, sys
from collections import defaultdict
T975 = {2: 12.706, 3: 4.303, 4: 3.182, 5: 2.776, 6: 2.571, 7: 2.447}
d = sys.argv[1]; NAME = re.compile(r'^W-(?P<t>[a-z0-9]+)-(?P<c>[a-z.]+)-w(?P<w>\d+)-r(?P<r>\d+)\.log$')
reps = defaultdict(list); bad = []
for f in sorted(os.listdir(d)):
    m = NAME.match(f)
    if not m: continue
    xs = [json.loads(l[l.find('COSTJSON ')+9:]) for l in open(os.path.join(d, f), errors='replace') if 'COSTJSON ' in l]
    if len(xs) != int(m['w']): bad.append(f); continue
    reps[(m['t'], m['c'], int(m['w']))].append(statistics.mean(x['mean_ns'] for x in xs) / 1000)
print('| cell | workers | tag | reps | median us | min..max | mean +- 95% CI |'); print('|---|---|---|---|---|---|---|')
med = {}
for (t, c, w), v in sorted(reps.items(), key=lambda kv: (kv[0][1], kv[0][2], kv[0][0])):
    ci = T975.get(len(v), 1.96) * statistics.stdev(v) / len(v) ** 0.5 if len(v) > 1 else 0
    med[(t, c, w)] = statistics.median(v)
    print(f'| {c} | {w} | {t} | {len(v)} | {statistics.median(v):.1f} | {min(v):.1f}..{max(v):.1f} | {statistics.mean(v):.2f} +- {ci:.2f} |')
print(); print('| cell | workers | main | tip | tip vs main |'); print('|---|---|---|---|---|')
for (t, c, w) in sorted(med, key=lambda k: (k[1], k[2])):
    if not t.startswith('tip') or ('main' + t[3:], c, w) not in med: continue
    a, b = med[('main' + t[3:], c, w)], med[(t, c, w)]
    print(f'| {c} | {w} | {a:.1f} | {b:.1f} | {100*(b/a-1):+.1f}% |')
if bad: print('\nincomplete:', ', '.join(bad))
