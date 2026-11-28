#!/usr/bin/env python3
"""md-waits.py <log>...: per log, mean over workers of the wait timers and probe steps, per commit (us), top entries."""
import json, sys

TOP = int(__import__('os').environ.get('TOP', '18'))
for path in sys.argv[1:]:
    rows = []
    for line in open(path):
        if 'COSTJSON ' in line:
            rows.append(json.loads(line.split('COSTJSON ', 1)[1]))
    if not rows:
        print(f'{path}: no COSTJSON'); continue
    n = len(rows); commits = rows[0]['commits']
    mean = sum(r['mean_ns'] for r in rows) / n / 1e3
    wall = max(r['wall_ns_per_commit'] for r in rows)
    print(f'== {path.split("/")[-1]}: workers={n} mean_lat={mean:.1f}us thr={n*1e9/wall:.0f}/s')
    waits = {}
    for r in rows:
        for k, (c, ns) in r['waits'].items():
            a = waits.setdefault(k, [0, 0]); a[0] += c; a[1] += ns
    items = sorted(waits.items(), key=lambda kv: -kv[1][1])[:TOP]
    print('  waits (calls/commit, us/commit):')
    for k, (c, ns) in items:
        print(f'    {k:55s} {c/n/commits:7.1f} {ns/n/commits/1e3:8.2f}')
    if rows[0].get('probe'):
        steps = {}
        for r in rows:
            for k, v in r['probe']['steps'].items():
                steps[k] = steps.get(k, 0) + v['ns']
        print('  steps (us/commit):')
        for k, ns in sorted(steps.items(), key=lambda kv: -kv[1])[:TOP]:
            print(f'    {k:55s} {ns/n/commits/1e3:8.2f}')
        ev = {}
        for r in rows:
            for k, v in (r['probe'].get('events') or {}).items():
                ev[k] = ev.get(k, 0) + (v if isinstance(v, (int, float)) else v.get('count', 0))
        if ev:
            print('  events (per commit):')
            for k, c in sorted(ev.items()):
                print(f'    {k:55s} {c/n/commits:8.3f}')
