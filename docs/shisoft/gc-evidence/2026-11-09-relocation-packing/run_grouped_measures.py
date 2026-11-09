import os,sys,subprocess,json
from pathlib import Path
out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
launches=[]
for label,sizes in [('grouped-small','128,1024'),('grouped-large','8192')]:
 env=os.environ.copy();env.update(WASMTIME_GC_MEASURE_PROFILE='0',WASMTIME_GC_MEASURE_COPY_PRIMITIVES='1',WASMTIME_GC_MEASURE_LEDGER=str(out/(label+'.jsonl')),WASMTIME_GC_MEASURE_STORAGE_DIR='/home/shisoft/.cache/wasmtime-gc-storage',WASMTIME_GC_MEASURE_SIZES=sizes,WASMTIME_GC_MEASURE_RETAINED_LARGE_ARRAY='0',WASMTIME_GC_MEASURE_LOG_BLOCKS='1024')
 cmd=[sys.executable,str(out/'run_check.py'),label,'mvcc','runtime::transaction::durable_gc_measurement_tests::retained::durable_gc_retained_view_measurements','--ignored','--exact','--nocapture']
 launches.append({'label':label,'command':cmd,'env':{k:v for k,v in env.items() if k.startswith('WASMTIME_GC_MEASURE_')}})
 (out/'grouped-measure-launches.json').write_text(json.dumps(launches,indent=2)+'\n')
 subprocess.run(cmd,cwd=root,env=env,check=True)
 subprocess.run([sys.executable,str(out/'bind_sources.py'),label],cwd=root,check=True)
 with (out/(label+'-audit.json')).open('w') as f:subprocess.run([sys.executable,str(out/'audit_copy.py'),str(out/(label+'.jsonl'))],stdout=f,check=True)
