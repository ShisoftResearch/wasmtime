from pathlib import Path
import json,sys,subprocess
p=Path(sys.argv[1]);base=json.loads(subprocess.check_output([sys.executable,str(Path(__file__).with_name('audit_phases.py')),str(p)]))
rows=[json.loads(s) for s in p.read_text().splitlines()];assert rows[0]['copy_primitives_enabled'] is True
fields=['calls','nanos','read_bytes','write_bytes','flush_calls','flush_requested_bytes','fences']
for c in [r for r in rows if r['record']=='interleaved_cycle']:
 calls=[r for r in rows if r['record']=='retained_gc_call' and r['cycle']=='interleaved' and (r['objects'],r['array_length'])==(c['objects'],c['array_length'])]
 for phase,total in c['copy_primitives'].items():
  assert total['valid'] is True
  for f in fields:assert sum(r['copy_primitives'][phase][f] for r in calls)==total[f],(phase,f)
 for r in calls:
  assert all(s['valid'] for s in r['copy_primitives'].values())
  assert sum(s['nanos'] for s in r['copy_primitives'].values())<=r['elapsed_ns']
  io=r['application_io']['delta']
  assert sum(s['fences'] for s in r['copy_primitives'].values())<=io['fence_data_successful_calls']+io['fence_all_successful_calls']
  for f,outer in [('read_bytes','read_successful_bytes'),('write_bytes','write_successful_bytes')]:assert sum(s[f] for s in r['copy_primitives'].values())<=io[outer]
 for phase in ['source_validation','readback']:
  assert c['copy_primitives'][phase]['fences']==c['copy_primitives'][phase]['write_bytes']==0
 copied=sum(r['copied_objects'] for r in calls)
 assert c['copy_primitives']['allocate']['calls']==c['copy_primitives']['finish']['calls']==copied
 for case in base['cases']:
  if (case['objects'],case['array_length'])==(c['objects'],c['array_length']):case['copy_primitives']=c['copy_primitives']
base['copy_observations_valid']=True
print(json.dumps(base,indent=2))
