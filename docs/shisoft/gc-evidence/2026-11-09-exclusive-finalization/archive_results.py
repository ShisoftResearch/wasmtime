from pathlib import Path
import json,hashlib,gzip,subprocess,sys
out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
dest=root/'docs/shisoft/gc-evidence/2026-11-09-exclusive-finalization'
dest.mkdir(parents=True,exist_ok=True)
sha=lambda b:hashlib.sha256(b).hexdigest()
files={}
def save(name,data):
 (dest/name).write_bytes(data);files[name]=sha(data)
runs=[json.loads(s) for s in (out/'runs.jsonl').read_text().splitlines()]
for run in runs:
 label=run['label'];save(label+'.log.gz',gzip.compress((out/(label+'.log')).read_bytes(),mtime=0))
for name in ['archive_results.py','compare_measures.py','comparison.json','audit_phases.py','audit-negative-controls.json','baseline-instrumentation.patch','run_check.py','bind_sources.py','run_packed_measures.py','packed-measure-launches.json']:
 if name.endswith('.patch'):
  save(name+'.gz',gzip.compress((out/name).read_bytes(),mtime=0))
  (dest/name).unlink(missing_ok=True)
 else:save(name,(out/name).read_bytes())
measurements=[]
for label in ['baseline-small','baseline-large','packed-small','packed-large']:
 ledger=out/(label+'.jsonl');rows=[json.loads(s) for s in ledger.read_text().splitlines()]
 assert rows[-1]=={'record':'complete','passed':True}
 audit=json.loads((out/(label+'-audit.json')).read_text());assert audit['passed']
 save(label+'.jsonl.gz',gzip.compress(ledger.read_bytes(),mtime=0))
 save(label+'-audit.json',(out/(label+'-audit.json')).read_bytes())
 save(label+'-compiled-sources.json',(out/(label+'-compiled-sources.json')).read_bytes())
 summaries=[]
 for case in audit['cases']:
  n=case['objects'];a=case['array_length']
  calls=[r for r in rows if r['record']=='retained_gc_call' and r['cycle']=='interleaved' and r['objects']==n and r['array_length']==a]
  c=next(r for r in rows if r['record']=='interleaved_cycle' and r['objects']==n and r['array_length']==a)
  summaries.append({**case,'encoded_control_records':sum(r['control_capture_encoded_records'] for r in calls),'encoded_control_bytes':sum(r['control_capture_encoded_bytes'] for r in calls),'copied_objects':sum(r['copied_objects'] for r in calls),'durable_batches':sum(r['durable_batches'] for r in calls),'application_commits':c['application_commits'],'exclusive_after_open_ns_max':c['exclusive_after_open_ns_max'],'inventories':[c[k] for k in ('inventory_e','inventory_f','inventory_next_cycle')]})
 measurements.append({'label':label,'ledger_sha256':sha(ledger.read_bytes()),'run':rows[0],'summaries':summaries,'cpu_sampling':{'enabled':label.endswith('large'),'event':'cpu-clock:u','frequency_hz':49,'call_graph':'dwarf,8192'} if label.endswith('large') else {'enabled':False}})
for label in ['packing-full-mvcc-final','packing-full-default-final']:
 save(label+'-compiled-sources.json',(out/(label+'-compiled-sources.json')).read_bytes())
# Bind final compiled Rust inputs to the present source window, separately for each feature set.
validation=[]
for label in ['packing-full-mvcc-final','packing-full-default-final','packed-small','packed-large']:
 b=json.loads((out/(label+'-compiled-sources.json')).read_text())
 for name,h in b['compiled_inputs'].items():
  path=Path(name);path=path if path.is_absolute() else root/path
  assert sha(path.read_bytes())==h,(label,name)
 validation.append({'label':label,'binary_sha256':b['binary_sha256'],'compiled_input_count':b['compiled_input_count'],'all_current_inputs_match':True})
assert validation[0]['binary_sha256']==validation[2]['binary_sha256']==validation[3]['binary_sha256']
for name in ['baseline-large-perf-self.txt','baseline-large-perf-inclusive.txt','packed-large-perf-self.txt']:
 if (out/name).exists():
  save(name+'.gz',gzip.compress((out/name).read_bytes(),mtime=0))
  (dest/name).unlink(missing_ok=True)
record={'date':'2026-11-09','runs':runs,'measurements':measurements,'final_source_validation':validation,'qualification':'Single finite debug-build ext4 trials on fresh mapped files; 128/1024 no CPU sampling; both 8192 trials use identical 49Hz user CPU sampling. Allocation profiling disabled in all four measurement invocations. Successful public GC API time excludes ledger/observer/guest-call overhead. Returned-admission exclusive totals include final sealing and physical maintenance; not isolated F or one contiguous wall pause. I/O counters are application primitive requests, not device traffic; warm OS caches allowed. Same four intervening commits, complete populated-head/tail/alias checks and N->N+1->N inventory assertions. No throughput distribution, power-loss, TB-scale, RAM-cap or global-optimality claim. Failed development runs retained and excluded from final qualification.','perf_raw_external':{name:sha((out/name).read_bytes()) for name in ['baseline-large.perf.data','packed-large.perf.data']}}
save('runs.json',(json.dumps(record,indent=2)+'\n').encode())
save('index.json',(json.dumps({'files_sha256':files,'source_head_at_validation':subprocess.check_output(['git','rev-parse','HEAD'],cwd=root,text=True).strip()},indent=2)+'\n').encode())
print('Archived',len(runs),'runs and',len(files),'files to',dest)
