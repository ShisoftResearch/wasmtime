"""Median/min/max summaries of untouched schema-2 trial observations."""
from pathlib import Path
import hashlib,json,statistics,sys
here=Path(__file__).resolve().parent
prefix=sys.argv[1] if len(sys.argv)>1 else 'final-schema2'
rows=[];inputs={}
for name in ['table','offset','table-mvcc','offset-mvcc','moving','moving-mvcc']:
 p=here/f'{prefix}-{name}.json'
 if not p.exists():continue
 raw=json.loads(p.read_text());inputs[p.name]=hashlib.sha256(p.read_bytes()).hexdigest()
 for collector,workload in sorted({(x['collector'],x['workload']) for x in raw}):
  group=[x for x in raw if x['collector']==collector and x['workload']==workload]
  metrics={
   'cycle_ms':[x['cycle_nanos']/1e6 for x in group],
   'max_public_call_ms':[x['max_public_call_nanos']/1e6 for x in group],
   'max_closed_window_ms':[x['closed_admission_windows']['max_nanos']/1e6 for x in group],
   'volatile_gc_ms':[x['volatile_gc']['nanos']/1e6 for x in group],
   'volatile_capacity_bytes':[x['volatile_gc']['capacity_bytes'] for x in group],
   'reopen_ms':[x['reopen_nanos']/1e6 for x in group],
   'root_inventories':[sum(p['root_inventories'] for p in x['by_entry_phase'].values()) for x in group],
  }
  rows.append(dict(profile=name,collector=collector,workload=workload,trials=len(group),metrics={k:dict(median=statistics.median(v),minimum=min(v),maximum=max(v)) for k,v in metrics.items()}))
(here/f'{prefix}-summary.json').write_text(json.dumps(dict(scope='Three-trial debug observations, not percentiles or hard bounds; closed windows include polling/driver time; no guest work inserted between polls; warm-cache reopen.',inputs=inputs,groups=rows),indent=2)+'\n')
print(prefix,len(rows),'groups')
