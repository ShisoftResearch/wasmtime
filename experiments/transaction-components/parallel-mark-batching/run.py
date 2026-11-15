#!/usr/bin/env python3
"""Serialized paired A/B measurements of actual immutable-E marking and full GC."""
import argparse, hashlib, json, math, os, pathlib, platform, random, statistics, subprocess, time

parser = argparse.ArgumentParser()
parser.add_argument('--binary', type=pathlib.Path, required=True)
parser.add_argument('--data-dir', type=pathlib.Path, required=True)
parser.add_argument('--output', type=pathlib.Path, required=True)
parser.add_argument('--cpus', default='8-11')
parser.add_argument('--nodes', default='256,1024')
parser.add_argument('--pairs', type=int, default=8)
parser.add_argument('--log-blocks', type=int, default=4096)
args = parser.parse_args()
assert args.data_dir.is_dir()
args.output.mkdir(parents=True, exist_ok=False)
binary = args.binary.resolve()
shapes = ['chain', 'broad', 'duplicate', 'star']
sizes = [int(n) for n in args.nodes.split(',')]

def sha(path): return hashlib.sha256(path.read_bytes()).hexdigest()
def capture(command):
    p = subprocess.run(command, capture_output=True, text=True)
    return dict(command=command, returncode=p.returncode, stdout=p.stdout, stderr=p.stderr)

def cpu_stat():
    return {line.split()[0]:list(map(int,line.split()[1:])) for line in pathlib.Path('/proc/stat').read_text().splitlines() if line.startswith('cpu')}

def host():
    return dict(time_utc=time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),
                load=pathlib.Path('/proc/loadavg').read_text().strip(), cpu_stat=cpu_stat())

plan=[]
rng=random.Random(20261114)
for rep in range(args.pairs):
    cells=[(shape,n) for n in sizes for shape in shapes]
    rng.shuffle(cells)
    for shape,n in cells:
        # Exactly counterbalanced order within every workload, plus randomized cell order.
        modes=['baseline','batched'] if rep%2==0 else ['batched','baseline']
        for mode in modes:plan.append(dict(shape=shape,nodes=n,pair=rep,mode=mode))
metadata=dict(schema=1,binary=str(binary),binary_sha256=sha(binary),runner_sha256=sha(pathlib.Path(__file__)),
    platform=platform.platform(),cpus=args.cpus,affinity=sorted(os.sched_getaffinity(0)),pairs=args.pairs,
    log_blocks=args.log_blocks,lscpu=capture(['lscpu']),mount=capture(['findmnt','-T',str(args.data_dir),'-o','TARGET,SOURCE,FSTYPE,OPTIONS,UUID']),
    rustc=capture(['rustc','-Vv']),before=host(),primary_metrics=['mark_ns','gc_ns'],
    scope='Single-version object-table FileBacked; four marker workers; one fresh process and storage directory per trial; compilation and setup excluded; process-warm page caches; same A/B executable and coarse instrumentation; no host power loss.')
(args.output/'metadata.json').write_text(json.dumps(metadata,indent=2)+'\n')
(args.output/'plan.json').write_text(json.dumps(plan,indent=2)+'\n')
rows=[]
# Warmups are recorded separately and never pooled into the paired estimates.
work=[dict(shape=s,nodes=min(sizes),mode=m,pair=-1) for s in shapes for m in ['baseline','batched']]+plan
for index,case in enumerate(work):
    assert sha(binary)==metadata['binary_sha256'],'binary changed during campaign'
    command=['taskset','-c',args.cpus,str(binary),'--shape',case['shape'],'--nodes',str(case['nodes']),
             '--data-dir',str(args.data_dir.resolve()),'--log-blocks',str(args.log_blocks)]
    before=host();started=time.monotonic()
    p=subprocess.run(command,env=dict(os.environ,WASMTIME_GC_MARK_BATCHING=case['mode']),capture_output=True,text=True,timeout=180)
    stem=f'{index:03d}-{case["shape"]}-{case["nodes"]}-{case["pair"]}-{case["mode"]}'
    stdout=args.output/(stem+'.stdout');stderr=args.output/(stem+'.stderr')
    stdout.write_text(p.stdout);stderr.write_text(p.stderr)
    row=dict(case=case,command=command,exit_code=p.returncode,process_wall_seconds=time.monotonic()-started,
             stdout_sha256=sha(stdout),stderr_sha256=sha(stderr),before=before,after=host())
    rows.append(row)
    if p.returncode:
        (args.output/'results.json').write_text(json.dumps(rows,indent=2)+'\n')
        raise RuntimeError(f'{stem}: {p.stderr[-2000:]}')
    result=json.loads(p.stdout);row['result']=result
    assert all(result[k]==case[k] for k in ['shape','nodes','mode'])
    assert result['marked_objects']==2*case['nodes'] and result['workers']==4
    assert result['before']==result['after']==result['reopened']==case['nodes']*(case['nodes']-1)//2
    assert not result['offsets'] and not result['mvcc']
    (args.output/'results.json').write_text(json.dumps(rows,indent=2)+'\n')
    print(f'{index+1}/{len(work)} {stem}: mark_ms={result["mark_ns"]/1e6:.3f} gc_ms={result["gc_ns"]/1e6:.3f}',flush=True)
summary=[]
for shape in shapes:
    for n in sizes:
        selected=[r for r in rows if r['case']['shape']==shape and r['case']['nodes']==n and r['case']['pair']>=0]
        pairs=[]
        for rep in range(args.pairs):
            pair={r['case']['mode']:r['result'] for r in selected if r['case']['pair']==rep}
            assert pair['baseline']['discovery_input_ids']==pair['batched']['discovery_input_ids']
            assert pair['batched']['published_ids']<=pair['baseline']['published_ids']
            assert pair['batched']['publication_locks']<pair['baseline']['publication_locks']
            pairs.append(pair)
        cell=dict(shape=shape,nodes=n,pairs=args.pairs,metrics={})
        for metric in ['mark_ns','gc_ns','publication_locks','published_ids']:
            logs=[math.log(p['batched'][metric]/p['baseline'][metric]) for p in pairs]
            ratio=math.exp(statistics.mean(logs));sampler=random.Random(20261114)
            boot=sorted(math.exp(statistics.mean(sampler.choices(logs,k=len(logs)))) for _ in range(10000))
            cell['metrics'][metric]=dict(baseline_geomean=math.exp(statistics.mean(math.log(p['baseline'][metric]) for p in pairs)),
                batched_geomean=math.exp(statistics.mean(math.log(p['batched'][metric]) for p in pairs)),
                batched_over_baseline=ratio,percent_reduction=100*(1-ratio),
                percent_reduction_95ci=[100*(1-boot[9750]),100*(1-boot[249])],
                baseline_values=[p['baseline'][metric] for p in pairs],batched_values=[p['batched'][metric] for p in pairs])
        summary.append(cell)
metadata['after']=host();metadata['completed']=True
(args.output/'metadata.json').write_text(json.dumps(metadata,indent=2)+'\n')
(args.output/'summary.json').write_text(json.dumps(summary,indent=2)+'\n')
print(json.dumps(summary,indent=2))
