#!/usr/bin/env python3
"""Serial, affinity-checked supplement campaign; preserves every receipt.

Run the orchestrator with taskset -c 2. Native CPU, NUMA node and data base use WASMTIME_READ_COST_{CPU,NUMA_NODE,DATA}.
Children use numactl (defaults CPU 14/node 0) and are held at
the ready/go gate until /proc confirms their actual affinity. No compilation.
"""
import argparse
from collections import defaultdict
import csv
import hashlib
import itertools
import json
import os
from pathlib import Path
import statistics
import subprocess
import time

from validate import validate_native, require

ROOT = Path(os.environ.get('WASMTIME_READ_COST_ROOT',str(Path(__file__).resolve().parents[3]))).expanduser().resolve()
SOURCE = ROOT / 'crates/wasmtime/src/runtime/transaction/read_cost_snapshot.rs'

CPU = int(os.environ.get('WASMTIME_READ_COST_CPU','14'))
NUMA_NODE = int(os.environ.get('WASMTIME_READ_COST_NUMA_NODE','0'))
require(CPU >= 0 and NUMA_NODE >= 0, 'CPU and NUMA node must be nonnegative')
DATA = Path(os.environ['WASMTIME_READ_COST_DATA']).expanduser().resolve() if 'WASMTIME_READ_COST_DATA' in os.environ else None


def placed(args):
    return ['numactl','--all',f'--physcpubind={CPU}',f'--membind={NUMA_NODE}',*args]


def data_path(base, folder):
    return DATA/base.parent.name/base.name/folder.name/'store' if DATA is not None else folder/'store'


def placement(pid, folder):
    status = Path(f'/proc/{pid}/status').read_text()
    maps = Path(f'/proc/{pid}/numa_maps').read_text()
    (folder/'placement.status').write_text(status); (folder/'placement.numa_maps').write_text(maps)
    fields = dict(line.split(':',1) for line in status.splitlines() if ':' in line)
    allowed = fields['Cpus_allowed_list'].strip()
    require(allowed == str(CPU), f'native CPU affinity {allowed} != {CPU}')
    policies = sorted({line.split()[1] for line in maps.splitlines() if len(line.split()) >= 2})
    require(f'bind:{NUMA_NODE}' in policies, 'requested membind policy not observed: '+str(policies))
    require(all(p == f'bind:{NUMA_NODE}' for p in policies if p.startswith('bind:')), 'foreign membind policy')
    return {'pid':pid, 'cpu_affinity':allowed, 'mems_allowed_list':fields['Mems_allowed_list'].strip(),
            'numa_policies':policies, 'membind_policy_observed':True,
            'status_sha256':sha(folder/'placement.status'), 'numa_maps_sha256':sha(folder/'placement.numa_maps')}


def storage_provenance(data):
    result = {'data_dir':str(data), 'statx_dax':None,
              'statx_dax_status':'not queried; independent backend witness required', 'files':{}}
    for name,path in [('data_dir',data),('log',data/'log'),('memory',data/'memory')]:
        if path.exists():
            st=path.stat();result['files'][name]={'st_dev':st.st_dev,'dev_major':os.major(st.st_dev),
                'dev_minor':os.minor(st.st_dev),'inode':st.st_ino,'size':st.st_size,'allocated_bytes':st.st_blocks*512}
    return result


def sha(path): return hashlib.sha256(path.read_bytes()).hexdigest()
def write(path, value): path.write_text(json.dumps(value, indent=2, sort_keys=True) + '\n')


def cases(stage):
    rows = []
    if stage == 'smoke':
        for observe, op, history, selection in itertools.product([False, True], ['select', 'admission', 'resolve', 'project'], [0, 1, 8, 64], ['old', 'current']):
            rows.append(dict(observe=observe, operation=op, history=history, selection=selection, iterations=3, calls=2, warmup=False, repetition=0))
        for observe, op, selection in itertools.product([False, True], ['select', 'admission', 'resolve', 'project'], ['old', 'current']):
            rows.append(dict(observe=observe, operation=op, history=8, selection=selection, iterations=3, calls=2, warmup=True, repetition=0))
    elif stage == 'timing':
        for repetition in range(1, 6):
            for history, selection in itertools.product([0, 1, 8, 64], ['old', 'current']):
                rows.append(dict(observe=False, operation='select', history=history, selection=selection, iterations=1000, calls=4, warmup=True, repetition=repetition))
            for op, selection in itertools.product(['admission', 'resolve', 'project'], ['old', 'current']):
                rows.append(dict(observe=False, operation=op, history=8, selection=selection, iterations={'admission':10_000_000,'resolve':10_000,'project':100_000}[op], calls=2, warmup=True, repetition=repetition))
    elif stage == 'counts':
        for op, history, selection in itertools.product(['select', 'admission', 'resolve', 'project'], [0, 1, 8, 64], ['old', 'current']):
            rows.append(dict(observe=True, operation=op, history=history, selection=selection, iterations=10, calls=2, warmup=True, repetition=1))
    return rows


def execute(base, folder, case, binaries, source_hash, commit):
    folder.mkdir(parents=True, exist_ok=False)
    binary = binaries['observe' if case['observe'] else 'bare']
    require(sha(SOURCE) == source_hash, 'frozen helper source changed')
    expected = {k:v for k,v in case.items() if k != 'repetition'}
    data = data_path(base,folder); data.parent.mkdir(parents=True,exist_ok=True)
    require(not data.exists(), 'data case path already exists; use a unique data base: '+str(data))
    command = placed([str(binary),'--data-dir',str(data)])
    for key in ['operation','history','selection','iterations','calls','warmup']:
        value = str(case[key]).lower() if type(case[key]) is bool else str(case[key])
        command += ['--'+key.replace('_','-'),value]
    command += ['--ready-file',str(folder/'ready.json'),'--go-file',str(folder/'go'), '--label',base.name]
    receipt = {'kind':base.name,'variant':'offset-mvcc-'+('observe' if case['observe'] else 'bare'),
               'cohort':expected,'repetition':case['repetition'],'command':command,
               'binary_sha256':sha(binary),'helper_sha256':source_hash,'commit':commit,
               'started':time.time(),'validated':False,'requested_cpu':CPU,'requested_numa_node':NUMA_NODE,
               'data_dir':str(data),'orchestrator_affinity':sorted(os.sched_getaffinity(0))}
    p = None
    try:
        with (folder/'stdout.json').open('wb') as stdout, (folder/'stderr.log').open('wb') as stderr:
            p = subprocess.Popen(command,stdout=stdout,stderr=stderr)
            deadline = time.monotonic()+120
            while True:
                if (folder/'ready.json').exists():
                    try: ready=json.loads((folder/'ready.json').read_text())
                    except json.JSONDecodeError: ready=None
                    if ready:
                        pid=ready['pid'];require(type(pid) is int and pid>0, 'invalid ready PID')
                        actual=placement(pid,folder)
                        receipt['actual_cpu_affinity']=actual['cpu_affinity'];receipt['placement']=actual;receipt['ready']=ready
                        (folder/'go').write_text('go\n');break
                if p.poll() is not None: break
                if time.monotonic()>deadline: p.kill();raise RuntimeError('readiness timeout')
                time.sleep(.01)
            try: receipt['exit_code']=p.wait(timeout=max(1,deadline-time.monotonic()))
            except subprocess.TimeoutExpired: p.kill();p.wait();raise RuntimeError('native case timeout')
        require(receipt['exit_code']==0,'native failure: '+(folder/'stdout.json').read_text()[:1500])
        receipt['driver']=validate_native((folder/'stdout.json').read_bytes(),expected)
        require(receipt.get('actual_cpu_affinity')==str(CPU),'no verified native affinity')
        receipt['validated']=True
    except Exception as error:
        if p is not None:
            if p.poll() is None: p.kill()
            receipt['exit_code']=p.wait()
        receipt['error']=str(error)
        raise
    finally:
        receipt['finished']=time.time();receipt['storage_provenance']=storage_provenance(data)
        write(folder/'receipt.json',receipt)
    return receipt


def describe(values):
    return {'n':len(values),'median':statistics.median(values),'min':min(values),'max':max(values),'range':max(values)-min(values)}


def summarize(root):
    rows=[];groups=defaultdict(list)
    for path in sorted(root.glob('*/case-*/receipt.json')):
        r=json.loads(path.read_text());require(r['validated'] and r['exit_code']==0,'invalid receipt')
        row=validate_native((path.parent/'stdout.json').read_bytes(),r['cohort'])
        require(row==r['driver'],'driver normalization changed')
        rows.append({'kind':r['kind'],'variant':r['variant'],'repetition':r['repetition'],
                     'receipt':str(path.relative_to(root)),**row})
        cohort={k:v for k,v in r['cohort'].items()};key=(r['kind'],r['variant'],json.dumps(cohort,sort_keys=True))
        groups[key].append(row)
    summary=[]
    for (kind,variant,key),values in sorted(groups.items()):
        counters=values[0]['mechanism_counts']
        summary.append({'kind':kind,'variant':variant,'cohort':json.loads(key),
                        'ns_per_operation':describe([r['ns_per_operation'] for r in values]),
                        'outer_ns_per_operation':describe([r['outer_ns_per_operation'] for r in values]),
                        'batch_elapsed_ns':describe([r['elapsed_ns'] for r in values]),
                        'outer_elapsed_ns':describe([r['outer_elapsed_ns'] for r in values]),
                        'mechanism_counts':counters})
    result={'schema':'offset-read-snapshot-summary-v1','ok':True,'observations':len(rows),'groups':summary,
            'scope':'separate physical helper kernels; batch setup outside batch timers/counters; outer includes setup',
            'additive_cost_claim':False,'complete_wasm_permission_cc_endpoint':False}
    write(root/'summary.json',result)
    with (root/'observations.csv').open('w',newline='') as stream:
        fields=['kind','variant','operation','history','selection','warmup','repetition','operations','iterations_per_call','calls','elapsed_ns','outer_elapsed_ns','ns_per_operation','outer_ns_per_operation','receipt','mechanism_counts_json']
        writer=csv.DictWriter(stream,fields,extrasaction='ignore');writer.writeheader()
        writer.writerows({**r,'mechanism_counts_json':json.dumps(r['mechanism_counts'],sort_keys=True)} for r in rows)
    lines=['# Registered snapshot physical helper measurements','',
           'Five repetitions for bare timing cohorts. Median [min, max], ns/operation. Placement is recorded per receipt.',
           'Batch scope excludes admission/scope setup and project preselection. Outer totals retain that work.',
           'Counts timings are diagnostic. These are separate helpers, not additive costs or complete Wasm permission/CC reads.','',
           '| Operation | History | Selection | Batch ns/op | Outer ns/op |',
           '| --- | ---: | --- | ---: | ---: |']
    for group in summary:
        if group['kind']!='timing':continue
        c=group['cohort'];b=group['ns_per_operation'];o=group['outer_ns_per_operation']
        lines.append(f"| {c['operation']} | {c['history']} | {c['selection']} | {b['median']:.2f} [{b['min']:.2f}, {b['max']:.2f}] | {o['median']:.2f} [{o['min']:.2f}, {o['max']:.2f}] |")
    lines += ['',f"Validated observations: {len(rows)}. See summary.json and observations.csv for all cohorts and counters.",'']
    (root/'summary.md').write_text('\n'.join(lines))
    return result


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root',type=Path);parser.add_argument('stage',choices=['smoke','timing','counts','summary'])
    parser.add_argument('--build-dir',type=Path);args=parser.parse_args()
    require(os.sched_getaffinity(0)=={2},'orchestrator must be pinned to CPU2')
    root=args.root.resolve()
    if args.stage=='summary':print(json.dumps({'observations':summarize(root)['observations']}));return
    require(args.build_dir is not None,'--build-dir required');build=args.build_dir.resolve()
    stage=root/args.stage;stage.mkdir(exist_ok=False)
    commit=os.environ.get('WASMTIME_READ_COST_SOURCE_COMMIT')
    manifest=os.environ.get('WASMTIME_READ_COST_BUILD')
    if not commit and manifest:
        commit=json.loads(Path(manifest).read_text()).get('base_commit')
    require(isinstance(commit,str) and bool(commit), 'set WASMTIME_READ_COST_SOURCE_COMMIT or WASMTIME_READ_COST_BUILD with base_commit; no git checkout required')
    source_hash=sha(SOURCE);plan=cases(args.stage)
    write(stage/'plan.json',{'cases':plan,'source_sha256':source_hash,'commit':commit,'requested_cpu':CPU,'requested_numa_node':NUMA_NODE,'data_base':str(DATA) if DATA is not None else None,'binaries':{name:sha(build/('snapshot-'+name)) for name in ['bare','observe']}})
    completed=[];start=time.time()
    for index,case in enumerate(plan):
        folder=stage/f'case-{index:04d}'
        receipt=execute(stage,folder,case,{name:build/('snapshot-'+name) for name in ['bare','observe']},source_hash,commit)
        completed.append(str(folder.relative_to(root)))
        print(json.dumps({'stage':args.stage,'done':index+1,'total':len(plan),'case':case,'ns_per_operation':receipt['driver']['ns_per_operation']}),flush=True)
    write(stage/'completion.json',{'ok':True,'count':len(completed),'cases':completed,'started':start,'finished':time.time(),'source_sha256':source_hash,'commit':commit})


if __name__=='__main__':main()
