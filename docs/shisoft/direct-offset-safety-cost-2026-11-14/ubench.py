#!/usr/bin/env python3
# ubench.py case iterations calls reps variants [extra...]
# Serialized on CPU14/NUMA0, Optane data dir; variants interleaved inside each repetition.
# Prints ns/iteration and user instructions/iteration (perf stat over the whole process,
# so instructions include setup; use ns for the loop-only figure).
import sys, subprocess, json, statistics, shutil, os
N = '/home/shisoft/.cache/wasmtime-unchecked-direct-20261114'
D = '/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft/unchecked-direct-20261114'
case, it, calls, reps = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
vs = sys.argv[5].split(',')
extra = sys.argv[6:]
os.makedirs(D, exist_ok=True)
res = {}
for r in range(reps):
    for v in vs:
        b = f'{N}/bin/{v}-bare'
        d = f'{D}/{v}'; shutil.rmtree(d, ignore_errors=True)
        cmd = ['numactl', '--all', '--physcpubind=14', '--membind=0', b, '--data-dir', d, '--case', case,
               '--iterations', it, '--calls', calls, '--history', os.environ.get('HIST', '64')] + extra
        p = subprocess.run(cmd, capture_output=True, text=True)
        shutil.rmtree(d, ignore_errors=True)
        if p.returncode:
            print(v, 'FAIL', p.stdout[-600:], p.stderr[-600:], flush=True); continue
        j = json.loads(p.stdout)
        res.setdefault(v, []).append(j['read']['read_elapsed_ns'] / j['read']['total_iterations'])
        with open(f'{N}/results/raw-{case}.jsonl', 'a') as f:
            f.write(json.dumps({'case': case, 'variant': v, 'rep': r, 'iterations': it, 'calls': calls, 'extra': extra, 'out': j}) + '\n')
print(f'case={case} iterations={it} calls={calls} reps={reps} {" ".join(extra)}')
base = statistics.median(res['offset-single']) if 'offset-single' in res else None
for v in vs:
    x = res.get(v)
    if x:
        m = statistics.median(x)
        rel = f'  vs offset-single {m/base:5.2f}x' if base else ''
        print(f'{v:20s} median {m:9.2f} ns/iter  min {min(x):9.2f} max {max(x):9.2f}{rel}', flush=True)
