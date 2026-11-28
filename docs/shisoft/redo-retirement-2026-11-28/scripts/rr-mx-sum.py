#!/usr/bin/env python3
"""rr-mx-sum.py <jsonl>...: F2 repro summary per (tree file, build, workers): statuses, commits/s, blocks retired per commit."""
import json, os, statistics, sys
rows = {}
for path in sys.argv[1:]:
    tree = os.path.basename(path).rsplit('.', 1)[0]
    for line in open(path):
        r = json.loads(line)
        if r.get('record') not in (None, 'result') and 'cell' not in r:
            continue
        if 'status' not in r or r.get('rep') is None:
            continue
        rows.setdefault((tree, r['build'], r['workers']), []).append(r)
print('| tree | build | W | ok / runs | commits/s median (min..max) | blocks retired / commit (min..max) | held by a group / commit | put off region-wide / commit | statuses |')
print('|---|---|---|---|---|---|---|---|---|')
for key in sorted(rows):
    rs = sorted(rows[key], key=lambda r: r['rep'])
    ok = [r for r in rs if r['status'] == 'ok']
    thr = [r['commits_per_s'] for r in ok]
    def per(name):
        xs = [(r.get('image_log_retirement') or {}).get(name) for r in ok]
        xs = [x / r['committed'] for x, r in zip(xs, ok) if x is not None and r['committed']]
        return xs
    ret, held, off = per('image_log_blocks_retired'), per('image_log_blocks_held_by_install_group'), per('image_log_retirements_put_off_region_wide')
    f = lambda xs: f'{statistics.median(xs):.3f} ({min(xs):.3f}..{max(xs):.3f})' if xs else '-'
    st = ','.join(sorted({r['status'] for r in rs}))
    t = f'{statistics.median(thr):,.0f} ({min(thr):,.0f}..{max(thr):,.0f})' if thr else '-'
    print(f'| {key[0]} | {key[1]} | {key[2]} | {len(ok)} / {len(rs)} | {t} | {f(ret)} | {f(held)} | {f(off)} | {st} |')
