#!/usr/bin/env python3
"""Audit accepted raw trials, provenance, graph/count oracles and paired estimates."""
import argparse, hashlib, json, math, pathlib, statistics

ap=argparse.ArgumentParser();ap.add_argument('directory',type=pathlib.Path)
a=ap.parse_args();root=a.directory
metadata=json.loads((root/'metadata.json').read_text())
rows=json.loads((root/'results.json').read_text())
plan=json.loads((root/'plan.json').read_text())
summary=json.loads((root/'summary.json').read_text())
assert metadata['completed']
assert hashlib.sha256(pathlib.Path(__file__).with_name('run.py').read_bytes()).hexdigest()==metadata['runner_sha256']
assert len(plan)==metadata['pairs']*len(summary)*2
assert len(rows)==len(plan)+8
assert [r['case'] for r in rows[8:]]==plan
for i,row in enumerate(rows):
 c=row['case'];stem=f'{i:03d}-{c["shape"]}-{c["nodes"]}-{c["pair"]}-{c["mode"]}'
 for suffix in ['stdout','stderr']:
  data=(root/(stem+'.'+suffix)).read_bytes()
  assert hashlib.sha256(data).hexdigest()==row[suffix+'_sha256'],stem
 assert row['exit_code']==0,stem
 r=json.loads((root/(stem+'.stdout')).read_text());assert r==row['result']
 assert all(c[k]==r[k] for k in ['shape','nodes','mode'])
 assert row['command'][:3]==['taskset','-c',metadata['cpus']]
 n=c['nodes'];shape=c['shape'];mode=c['mode']
 edges={'chain':n,'broad':8*n,'duplicate':64*n,'star':n-1}[shape]
 assert r['node_link_edges']==edges and r['live_objects']==r['marked_objects']==2*n
 assert r['before']==r['after']==r['reopened']==n*(n-1)//2
 assert r['workers']==4 and not r['offsets'] and not r['mvcc']
 assert 0<r['mark_ns']<r['gc_ns']
 assert r['discovery_input_ids']==edges+n+2
 if mode=='baseline':
  assert r['publication_locks']==edges+3*n+2
  assert r['published_ids']==edges+n+2
 else:
  extra=n if shape=='duplicate' else (n-1)//64 if shape=='star' else 0
  assert r['publication_locks']==2*n+1+extra
  assert r['published_ids']=={'chain':2*n+1,'broad':9*n+1,'duplicate':9*n+1,'star':2*n}[shape]
for cell in summary:
 selected=[r for r in rows if r['case']['pair']>=0 and all(r['case'][k]==cell[k] for k in ['nodes','shape'])]
 assert len(selected)==2*metadata['pairs']
 for metric,m in cell['metrics'].items():
  grouped={i:{r['case']['mode']:r['result'][metric] for r in selected if r['case']['pair']==i} for i in range(metadata['pairs'])}
  logs=[math.log(p['batched']/p['baseline']) for p in grouped.values()]
  ratio=math.exp(statistics.mean(logs))
  assert math.isclose(ratio,m['batched_over_baseline'],rel_tol=1e-12)
  assert math.isclose(100*(1-ratio),m['percent_reduction'],rel_tol=1e-12,abs_tol=1e-12)
  assert m['percent_reduction_95ci'][0]<=m['percent_reduction']<=m['percent_reduction_95ci'][1]
print(json.dumps(dict(status='passed',warmups=8,accepted_trials=len(plan),paired_cells=len(summary),
                     raw_stream_hashes_checked=2*len(rows),all_graph_oracles=True,all_exact_lock_and_id_counts=True)))
