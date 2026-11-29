#!/usr/bin/env python3
"""usage: la-run.py OUTDIR --trees T1,T2[,...] --variant-cases "offset:alias,array_scalar mvcc:alias table:cold_transactions"
                  [--seeds 0,1,...,10] [--reps 3] [--cpu 14] [--max-minutes 28] [--order-seed 1]

Step 4 timing runs (Selene; always under `timing-guard3.sh layout ...`). Runs $LA_ROOT/bin/<tree>-<variant>-s<seed>
for every tree, variant/case, seed and rep, pinned to one node-0 CPU, with the arguments of the Zero A/B
(n1s-ab.sh): history 8, parents 16; warm cases iterations 1000, calls 400, warm with 8 warmup calls;
cold_transactions iterations 1, calls 4000, temperature first. Fresh data dir on the Optane fsdax mount per run.
The run order is one random permutation (fixed --order-seed) of all runs, so trees, seeds and reps interleave in
time. One JSON per run: OUTDIR/<tree>__<variant>__<case>__s<seed>__r<rep>.json. Resumable: a run whose JSON exists
with ok=true is skipped; stops after --max-minutes (batches stay under the 30 min limit) and says how many remain.
"""
import argparse, json, os, random, shutil, subprocess, sys, time

ap = argparse.ArgumentParser(); ap.add_argument('out'); ap.add_argument('--trees', required=True)
ap.add_argument('--variant-cases', required=True); ap.add_argument('--seeds', default='0,1,2,3,4,5,6,7,8,9,10')
ap.add_argument('--reps', type=int, default=3); ap.add_argument('--cpu', default='14')
ap.add_argument('--max-minutes', type=float, default=28); ap.add_argument('--order-seed', type=int, default=1)
a = ap.parse_args()
R = os.environ.get('LA_ROOT', '/mnt/nvme-scratch/shisoft/layout-attr-20261128')
os.makedirs(a.out, exist_ok=True)
vc = [(v, c) for item in a.variant_cases.split() for v, cs in [item.split(':')] for c in cs.split(',')]
runs = [(t, v, c, int(s), r) for t in a.trees.split(',') for v, c in vc for s in a.seeds.split(',') for r in range(a.reps)]
random.Random(a.order_seed).shuffle(runs)


def done(p):
    try:
        return json.load(open(p)).get('ok') is True
    except Exception:
        return False


todo = [x for x in runs if not done(os.path.join(a.out, '%s__%s__%s__s%d__r%d.json' % x))]
D = f'/mnt/wasmtime-optane-gc/wasmtime-dcpmm/la-run-{os.getpid()}'
os.makedirs(D, exist_ok=True)
t0 = time.time(); n = 0
log = open(os.path.join(a.out, 'runs.log'), 'a')
log.write(f'{time.strftime("%F %T")} start {len(todo)} of {len(runs)} runs pid {os.getpid()}\n'); log.flush()
for (t, v, c, s, r) in todo:
    if time.time() - t0 > 60 * a.max_minutes:
        break
    b = f'{R}/bin/{t}-{v}-s{s}'
    base = os.path.join(a.out, f'{t}__{v}__{c}__s{s}__r{r}')
    dd = os.path.join(D, 'x'); shutil.rmtree(dd, ignore_errors=True)
    if c == 'cold_transactions':
        extra = ['--iterations', '1', '--calls', '4000', '--temperature', 'first']
    else:
        extra = ['--iterations', '1000', '--calls', '400', '--temperature', 'warm', '--warmup-calls', '8']
    cmd = ['taskset', '-c', a.cpu, b, '--data-dir', dd, '--case', c, '--history', '8', '--parents', '16', *extra,
           '--label', f'{t}-{v}-{c}-s{s}']
    with open(base + '.json', 'w') as fo, open(base + '.err', 'w') as fe:
        rc = subprocess.call(cmd, stdout=fo, stderr=fe)
    log.write(f'{t} {v} {c} s{s} r{r} rc={rc}\n'); log.flush(); n += 1
shutil.rmtree(D, ignore_errors=True)
left = len(todo) - n
log.write(f'{time.strftime("%F %T")} ran {n}, {left} left\n'); log.close()
print(f'ran {n}, {left} left')
sys.exit(0 if left == 0 else 3)
