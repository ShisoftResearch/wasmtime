from pathlib import Path
import hashlib,json,os,subprocess,sys,time

out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
pattern='runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_measurements'
base={'STORAGE_DIR':'/home/shisoft/.cache/wasmtime-gc-storage','CASES':'chain,shared-cycle,largearray',
      'NODES':'128','ARRAY_LEN':'8192','RESTARTS':'4','MIN_WORK_PER_EXIT':'96',
      'REUSE_ROUNDS':'1','LOG_BLOCKS':'512','MAX_CALLS':'200000',
      'MARK_BATCH_CUT':'true','RECOVERY_CUT':'true','MVCC_INTERLEAVING':'false',
      'CHURN_ROUNDS':'4','HISTORY_EVERY_BATCHES':'32','GC_BUDGET':'stress','PHASE_CUTS':''}
jobs={
 'late-array-mvcc':{'mode':'mvcc','settings':{'CASES':'largearray','MIN_WORK_PER_EXIT':'2048','MVCC_INTERLEAVING':'true','HISTORY_EVERY_BATCHES':'256'}},
 'late-graphs-mvcc':{'mode':'mvcc','settings':{'CASES':'chain,shared-cycle','MVCC_INTERLEAVING':'true','MIN_WORK_PER_EXIT':'120'}},
 'late-array-default':{'mode':'default','settings':{'CASES':'largearray','MIN_WORK_PER_EXIT':'2048','HISTORY_EVERY_BATCHES':'256'}},
 'late-graphs-default':{'mode':'default','settings':{'CASES':'chain,shared-cycle','MIN_WORK_PER_EXIT':'120'}},
 'phase-boundaries-mvcc':{'mode':'mvcc','settings':{'CASES':'shared-cycle','NODES':'128',
       'RESTARTS':'2','MIN_WORK_PER_EXIT':'64','CHURN_ROUNDS':'2','MVCC_INTERLEAVING':'true',
       'RECOVERY_CUT':'false','PHASE_CUTS':'closing,sealed,relocated,retired'}},
 'full-mvcc-final':{'mode':'mvcc','full':True},
 'full-default-final':{'mode':'default','full':True},
 'normal-release-512':{'mode':'mvcc','release':True,'settings':{'NODES':'512','ARRAY_LEN':'8192',
       'RESTARTS':'0','GC_BUDGET':'normal','MARK_BATCH_CUT':'false','RECOVERY_CUT':'false','REUSE_ROUNDS':'2'}},
 'normal-release-4096':{'mode':'mvcc','release':True,'settings':{'NODES':'4096','ARRAY_LEN':'32768',
       'RESTARTS':'0','GC_BUDGET':'normal','MARK_BATCH_CUT':'false','RECOVERY_CUT':'false','REUSE_ROUNDS':'2'}},
 'normal-release-interleaved-16384':{'mode':'mvcc','release':True,'settings':{'CASES':'largearray',
       'NODES':'16384','ARRAY_LEN':'131072','MAX_CALLS':'1000000','MVCC_INTERLEAVING':'true','RESTARTS':'0','GC_BUDGET':'normal',
       'MARK_BATCH_CUT':'false','RECOVERY_CUT':'false','REUSE_ROUNDS':'2'}},
 'normal-release-build':{'mode':'mvcc','release':True,'filter':'trace_measurement','no_run':True},
}
for label in sys.argv[1:]:
 job=jobs[label];settings={} if job.get('full') or job.get('no_run') else {**base,**job.get('settings',{})}
 if settings:
  settings['LEDGER']=str(out/(label+'.jsonl'))
  settings['PROVENANCE']='GC autopilot completion; normal config is public defaults with one slice per call'
 env={k:v for k,v in os.environ.items() if not k.startswith('WASMTIME_GC_INTERRUPT_')}
 env.update({'WASMTIME_GC_INTERRUPT_'+k:v for k,v in settings.items()})
 env.update(CARGO_TARGET_DIR='/home/shisoft/Dropbox/Code/Research/wasmtime/target',CARGO_BUILD_JOBS='4',CARGO_NET_OFFLINE='true')
 cmd=['cargo','test','-p','wasmtime','--lib','--offline','-j4']
 if job['mode']=='mvcc':cmd+=['--features','transaction-mvcc']
 if job.get('release'):cmd+=['--release']
 if job.get('no_run'):cmd+=['--no-run']
 else:
  cmd+=['--']
  if not job.get('full'):cmd+=[job.get('filter',pattern),'--ignored','--exact','--nocapture']
  cmd+=['--test-threads=4']
 record={'label':label,'mode':job['mode'],'profile':'release' if job.get('release') else 'debug',
         'command':cmd,'settings':settings,'kind':'compile' if job.get('no_run') else ('library_suite' if job.get('full') else 'native_matrix')}
 with (out/'launches.jsonl').open('a') as f:f.write(json.dumps(record)+'\n')
 print('START',label,flush=True);start=time.monotonic();log=out/(label+'.log')
 with log.open('x') as f:r=subprocess.run(cmd,cwd=root,env=env,stdout=f,stderr=subprocess.STDOUT)
 data=log.read_bytes();record.update(exit_code=r.returncode,seconds=round(time.monotonic()-start,3),log=str(log),log_sha256=hashlib.sha256(data).hexdigest())
 with (out/'runs.jsonl').open('a') as f:f.write(json.dumps(record)+'\n')
 print('END',label,record['exit_code'],record['seconds'],flush=True)
 print('\n'.join(data.decode(errors='replace').splitlines()[-25:]),flush=True)
 if r.returncode:sys.exit(r.returncode)
 if job.get('no_run'):continue
 subprocess.run([sys.executable,str(out/'bind_sources.py'),label],cwd=root,check=True)
 if job.get('full'):continue
 audit=[sys.executable,'tests/transaction_gc_measurements/audit_interruption.py',settings['LEDGER'],
        '--json-out',str(out/(label+'-audit.json')),'--report-out',str(out/(label+'-audit.md'))]
 if settings['MARK_BATCH_CUT']=='true' and settings['RECOVERY_CUT']=='true':audit+=['--require-cuts']
 with (out/(label+'-audit.log')).open('x') as f:r=subprocess.run(audit,cwd=root,stdout=f,stderr=subprocess.STDOUT)
 if r.returncode:
  print((out/(label+'-audit.log')).read_text(),flush=True);sys.exit(r.returncode)
 print('AUDIT PASS',label,flush=True)
