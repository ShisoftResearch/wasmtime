#!/usr/bin/env python3
"""Summarize raw measured trials; exclude calibration and warmups."""
import collections,csv,json,statistics
from pathlib import Path
HERE=Path(__file__).resolve().parent
raw=HERE/'remote-results';rows=[]
for phase in ('matrix','full'):
 for trial in json.loads((raw/phase/'results.json').read_text()):
  assert trial['exit_code']==0
  r=trial['result'];p=r['parameters'];gc=r['gc'];tx=r['transactions'];c=gc['counters']
  assert r['outputs']['after']==r['outputs']['expected_final']==r['outputs']['reopened']
  assert gc['application_unavailable_windows']['max_ns']>=gc['max_public_call_ns']
  row=dict(profile=('offset' if p['offsets'] else 'table')+('-mvcc' if p['mvcc'] else ''),shape=p['shape'],nodes=p['nodes_argument'],scheduling=p['scheduling'],mode=p['mode'],collector=p['collector'],trial=p['trial'])
  row.update(gc_wall_ms=gc['wall_interval_ns']/1e6,gc_api_ms=gc['api_time_sum_ns']/1e6,max_api_ms=gc['max_public_call_ns']/1e6,unavailable_max_ms=gc['application_unavailable_windows']['max_ns']/1e6,unavailable_total_ms=gc['application_unavailable_windows']['total_ns']/1e6,matched_ms=r['gc_plus_all_transactions_wall_ns']/1e6,reopen_ms=r['reopen']['combined_ns']/1e6,cpu_matched_ms=sum(r['process']['matched_interval_cpu'].values())/1e6,commits_during=tx['during_gc'],commits_after=tx['after_gc'],transaction_p50_ms=(tx['all']['p50_ns'] or 0)/1e6,transaction_max_ms=(tx['all']['max_ns'] or 0)/1e6,rss_before_mib=r['process']['before_gc']['vmrss_bytes']/2**20,rss_after_mib=r['process']['after_gc']['vmrss_bytes']/2**20,metadata_kib=c['metadata_payload_bytes']/1024,copied_kib=c['copied_record_bytes']/1024,marked=gc['marked_objects'],marked_excess=gc['conservative_marked_excess'],calls=gc['calls'])
  for n in ['retained_close','resident_cleanup','whole_dead','mixed_clean','control_prepare','control_finalize','control_retire','forget_control','control_capture_synchronous']:
   row[n+'_ms']=c[n+'_ns']/1e6
  rows.append(row)
assert len(rows)==360,len(rows)
with (HERE/'trials.csv').open('w') as f:
 w=csv.DictWriter(f,fieldnames=rows[0]);w.writeheader();w.writerows(rows)
keys=['profile','shape','nodes','scheduling','mode','collector'];groups=collections.defaultdict(list)
for r in rows:groups[tuple(r[k] for k in keys)].append(r)
summary=[]
for key,rs in sorted(groups.items()):
 assert len(rs)==3
 row=dict(zip(keys,key));row['repetitions']=len(rs)
 for name in rows[0]:
  if name in keys+['trial']:continue
  vals=[r[name] for r in rs]
  row[name+'_median']=statistics.median(vals)
  if name in ['gc_wall_ms','unavailable_max_ms','matched_ms','reopen_ms']:row[name+'_min']=min(vals);row[name+'_max']=max(vals)
 summary.append(row)
with (HERE/'summary.csv').open('w') as f:
 w=csv.DictWriter(f,fieldnames=summary[0]);w.writeheader();w.writerows(summary)
(HERE/'summary.json').write_text(json.dumps(summary,indent=2)+'\n')
print('verified',len(rows),'measured trials;',len(summary),'groups')
for shape,nodes in [('alias',32768),('distinct',4096)]:
 print('\n',shape,nodes,'natural/mutating')
 for r in summary:
  if (r['shape'],r['nodes'],r['scheduling'],r['mode'])==(shape,nodes,'natural','mutating'):
   print(r['profile'],r['collector'],'GC',round(r['gc_wall_ms_median'],2),'matched',round(r['matched_ms_median'],2),'pause',round(r['unavailable_max_ms_median'],2),'commitsduring',r['commits_during_median'],'excess',r['marked_excess_median'])
