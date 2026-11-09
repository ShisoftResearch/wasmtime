from pathlib import Path
import json,hashlib,gzip,subprocess,sys
out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
dest=root/'docs/shisoft/gc-evidence/2026-11-09-relocation-packing'
dest.mkdir(parents=True,exist_ok=True)
sha=lambda b:hashlib.sha256(b).hexdigest()
files={}
def save(name,data):
 (dest/name).write_bytes(data);files[name]=sha(data)
runs=[json.loads(s) for s in (out/'runs.jsonl').read_text().splitlines()]
for run in runs:
 label=run['label'];save(label+'.log.gz',gzip.compress((out/(label+'.log')).read_bytes(),mtime=0))
for name in ['archive_results.py','audit_copy.py','audit_phases.py','audit-negative-controls.json','run_check.py','bind_sources.py','run_grouped_measures.py','grouped-measure-launches.json','compare_copy.py','comparison.json','model-evidence-verification.txt','allocation-order-diagnostic.json']:
 save(name,(out/name).read_bytes())

measurements=[]
for label in ['copy-baseline-small-2','copy-baseline-large','grouped-small','grouped-large']:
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
  summaries.append({**case,'encoded_control_records':sum(r['control_capture_encoded_records'] for r in calls),'encoded_control_bytes':sum(r['control_capture_encoded_bytes'] for r in calls),'copied_objects':sum(r['copied_objects'] for r in calls),'durable_batches':sum(r['durable_batches'] for r in calls),'copy_primitives':c['copy_primitives'],'application_commits':c['application_commits'],'exclusive_after_open_ns_max':c['exclusive_after_open_ns_max'],'inventories':[c[k] for k in ('inventory_e','inventory_f','inventory_next_cycle')]})
 measurements.append({'label':label,'ledger_sha256':sha(ledger.read_bytes()),'run':rows[0],'summaries':summaries,'cpu_sampling':{'enabled':False},'copy_observer_enabled':True})
for label in ['grouped-full-mvcc-final','grouped-full-default-final']:
 save(label+'-compiled-sources.json',(out/(label+'-compiled-sources.json')).read_bytes())
# Bind final compiled Rust inputs to the present source window, separately for each feature set.
validation=[]
for label in ['grouped-full-mvcc-final','grouped-full-default-final','grouped-small','grouped-large']:
 b=json.loads((out/(label+'-compiled-sources.json')).read_text())
 for name,h in b['compiled_inputs'].items():
  path=Path(name);path=path if path.is_absolute() else root/path
  assert sha(path.read_bytes())==h,(label,name)
 validation.append({'label':label,'binary_sha256':b['binary_sha256'],'compiled_input_count':b['compiled_input_count'],'all_current_inputs_match':True})
assert validation[0]['binary_sha256']==validation[2]['binary_sha256']==validation[3]['binary_sha256']
historical=[]
for name,qualification in [('relocation-packing-parent-first-crash-20261109','Passed historical gate; superseded by current frozen model'),('relocation-packing-parent-dirty-first-20261109','Terminated with nonempty queue; NONPASS'),('relocation-packing-parent-dirty-zero-20261109','Completed historical no-power-crash gate; superseded')]:
 folder=Path('/home/shisoft/.cache/wasmtime-gc-tlc')/name
 for leaf in ['RelocationPacking.tla','check.cfg','check.log','inputs.json','qualification.json']:
  if (folder/leaf).exists():save(name+'-'+leaf+'.gz',gzip.compress((folder/leaf).read_bytes(),mtime=0))
 historical.append({'directory':str(folder),'qualification':qualification,'included_in_current_32_outcomes':False})
record={'date':'2026-11-09','runs':runs,'measurements':measurements,'final_source_validation':validation, 'qualification':'Finite debug-build ext4 trials on fresh mapped files with identical four intervening commits, complete head/tail/alias checks and N->N+1->N inventory assertions. Test-only copy observer enabled, allocation profiling and CPU sampling disabled in all four invocations. API times include active primitive-observer overhead; exclude Run begin/finish, ledger serialization, physical observers and guest-call overhead. Primitive times exclude I/O snapshots and cover only their scopes; they overlap runtime phase timers. Exclusive sums include F and maintenance across calls, not a single contiguous wall pause or a hard latency bound. Successful I/O counters are primitive requests, not device traffic. Warm OS caches allowed; no release-build throughput, TB-scale, power-loss or total-RAM claim. Failed development runs retained and excluded from final qualification.', 'historical_parent_model_runs':historical, 'discarded_diagnostic':json.loads((out/'allocation-order-diagnostic.json').read_text())}
save('runs.json',(json.dumps(record,indent=2)+'\n').encode())
save('index.json',(json.dumps({'files_sha256':files,'source_head_at_validation':subprocess.check_output(['git','rev-parse','HEAD'],cwd=root,text=True).strip()},indent=2)+'\n').encode())
print('Archived',len(runs),'runs and',len(files),'files to',dest)
