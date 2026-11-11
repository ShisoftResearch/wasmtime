#!/usr/bin/env python3
"""Run serialized, affinity-matched collector trials; retain every raw result."""
import argparse,hashlib,json,os,platform,random,subprocess,time
from pathlib import Path
ap=argparse.ArgumentParser();ap.add_argument('--phase',choices=['calibrate','warmup','matrix','full'],required=True)
a=ap.parse_args();w=Path.home()/'.cache/wasmtime-gc-comparison';data=Path('/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft')
out=w/'results'/a.phase;out.mkdir(parents=True,exist_ok=True)
assert data.is_dir()
profiles=['table','offset','table-mvcc','offset-mvcc'];collectors=['reference','retained','parallel']
def capture(cmd):
 p=subprocess.run(cmd,capture_output=True,text=True);return dict(command=cmd,exit_code=p.returncode,stdout=p.stdout,stderr=p.stderr)
meta=dict(phase=a.phase,utc=time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),platform=platform.platform(),affinity=sorted(os.sched_getaffinity(0)),load_before=Path('/proc/loadavg').read_text(),seed=20261111,
 mount=capture(['findmnt','-T',str(data),'-o','TARGET,SOURCE,FSTYPE,OPTIONS,UUID']),
 numa=capture(['numactl','--hardware']),binaries={p:hashlib.sha256((w/'bin'/p).read_bytes()).hexdigest() for p in profiles})
meta['runner_sha256']=hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
meta['runtime_commit']='8795edc61a'
meta['driver_source_sha256']=hashlib.sha256((w/'src/experiments/transaction-components/gc-comparison/src/main.rs').read_bytes()).hexdigest()
meta['log_blocks']=4096
(out/'metadata.json').write_text(json.dumps(meta,indent=2)+'\n')
cases=[]
if a.phase=='warmup':
 for profile in profiles:
  for shape in ['alias','distinct']:
   for c in collectors:cases.append((profile,shape,128,'natural','mutating',c,1))
elif a.phase=='calibrate':
 for shape,nodes in [('alias',32768),('distinct',4096)]:
  for c in collectors:cases.append(('table',shape,nodes,'natural','mutating',c,1))
else:
 for profile in profiles:
  for shape,scales in [('alias',[4096,32768]),('distinct',[128,4096])]:
   if a.phase=='full':scales=scales[-1:]
   for nodes in scales:
    for mode in (['quiescent'] if a.phase=='full' else ['quiescent','mutating']):
     for trial in range(1,4):
      order=collectors.copy();random.Random(f'20261111:{profile}:{shape}:{nodes}:{mode}:{trial}').shuffle(order)
      for c in order:cases.append((profile,shape,nodes,'full' if a.phase=='full' else 'natural',mode,c,trial))
(out/'planned-cases.json').write_text(json.dumps(cases,indent=2)+'\n')
summary=[]
for i,(profile,shape,nodes,scheduling,mode,c,trial) in enumerate(cases):
 cmd=['numactl','--physcpubind=0-7','--membind=0',str(w/'bin'/profile),'--collector',c,'--shape',shape,'--nodes',str(nodes),'--scheduling',scheduling,'--mode',mode,'--commits','64','--trial',str(trial),'--data-dir',str(data),'--log-blocks','4096']
 start=time.monotonic();p=subprocess.run(cmd,capture_output=True,text=True,timeout=240,env=dict(os.environ,TMPDIR=str(data/'tmp')))
 stem=f'{i:04d}-{profile}-{shape}-{nodes}-{mode}-{c}-t{trial}'
 (out/(stem+'.stdout')).write_text(p.stdout);(out/(stem+'.stderr')).write_text(p.stderr)
 row=dict(index=i,command=cmd,process_wall_seconds=time.monotonic()-start,exit_code=p.returncode,stdout_sha256=hashlib.sha256(p.stdout.encode()).hexdigest(),stderr_sha256=hashlib.sha256(p.stderr.encode()).hexdigest())
 if p.returncode==0:row['result']=json.loads(p.stdout)
 summary.append(row);(out/'results.json').write_text(json.dumps(summary,indent=2)+'\n')
 if p.returncode:
  print('FAILED',stem,p.stderr[-3000:],flush=True);raise SystemExit(p.returncode)
 r=row['result'];print(f"{i+1}/{len(cases)} {stem}: gc_ms={r['gc']['wall_interval_ns']/1e6:.3f} max_call_ms={r['gc']['max_public_call_ns']/1e6:.3f} commits_during={r['transactions']['during_gc']}",flush=True)
meta['load_after']=Path('/proc/loadavg').read_text();meta['completed_utc']=time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime());(out/'metadata.json').write_text(json.dumps(meta,indent=2)+'\n')
