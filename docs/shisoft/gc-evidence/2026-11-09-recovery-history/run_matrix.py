import os,subprocess,sys,json,time
from pathlib import Path
out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
plans=[('exclusive-default-sampled','default',128,8192,False),('exclusive-mvcc-sampled','mvcc',128,8192,False),('interleaved-mvcc-sampled','mvcc',256,16384,True)]
if len(sys.argv)>1:plans=[next(p for p in plans if p[0]==label) for label in sys.argv[1:]]
for label,mode,nodes,array,interleaved in plans:
 settings={'LEDGER':str(out/(label+'.jsonl')),'STORAGE_DIR':'/home/shisoft/.cache/wasmtime-gc-storage','CASES':'chain,shared-cycle,largearray','NODES':str(nodes),'ARRAY_LEN':str(array),'RESTARTS':'8','REUSE_ROUNDS':'2','LOG_BLOCKS':'512','MAX_CALLS':'100000','MARK_BATCH_CUT':'true','RECOVERY_CUT':'true','MVCC_INTERLEAVING':str(interleaved).lower(),'CHURN_ROUNDS':'4','HISTORY_EVERY_BATCHES':'32'}
 env={k:v for k,v in os.environ.items() if not k.startswith('WASMTIME_GC_INTERRUPT_')}
 env.update({'WASMTIME_GC_INTERRUPT_'+k:v for k,v in settings.items()})
 cmd=[sys.executable,str(out/'run_check.py'),label,mode,'runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_measurements','--ignored','--exact','--nocapture']
 with (out/'matrix-launches.jsonl').open('a') as f:f.write(json.dumps({'label':label,'settings':settings,'command':cmd})+'\n')
 result=subprocess.run(cmd,cwd=root,env=env)
 if result.returncode:sys.exit(result.returncode)
 for extra in [[sys.executable,str(out/'bind_sources.py'),label],[sys.executable,'tests/transaction_gc_measurements/audit_interruption.py',settings['LEDGER'],'--require-cuts','--json-out',str(out/(label+'-audit.json')),'--report-out',str(out/(label+'-audit.md'))]]:
  result=subprocess.run(extra,cwd=root)
  if result.returncode:sys.exit(result.returncode)
