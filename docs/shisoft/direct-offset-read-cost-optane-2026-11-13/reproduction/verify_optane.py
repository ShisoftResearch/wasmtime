from pathlib import Path
import json,hashlib,sys,importlib.util
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113');R=C/'src';D=R/'experiments/transaction-components/offset-read-cost';S=R/'experiments/transaction-components/offset-read-snapshot'
load=lambda p:json.loads(p.read_text())
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
sys.path.insert(0,str(D));from summarize import collect
b=load(C/'build-v5/build.json');assert b['complete'];art={a['label']:a for a in b['artifacts']}
for a in art.values():assert sha(Path(a['binary']))==a['binary_sha256']
for a in b['snapshot_build'].values():assert sha(Path(a['binary']))==a['sha256']
for n,h in load(C/'build-v5/sources.json').items():assert sha(R/n)==h,('compiled source changed',n)
start=load(C/'campaign-start.json');assert start['statx_witness']['effective_dax'];assert start['placement']['cpu']==14 and start['placement']['numa_node']==0
expected_dev=Path(start['statx_witness']['file']).stat().st_dev
counts={};hashes=0;profiles=0;samples=0;events=0;numa_checks=0;storage_checks=0
for name,expected in [('smoke-v1',105),('pilot-v1',2),('timing-v1',380),('counts-v1',76),('hardware-v1',120),('kernels-v1',63),('perturbation-v1',72),('counts-matched-v1',12)]:
 p=C/name;rows,s=collect(p);assert s['ok']and s['campaign_complete'];assert len(rows)==expected
 inputs=load(p/'inputs.json');assert inputs['build_sha256']==sha(C/'build-v5/build.json')
 for folder in load(p/'completion.json')['cases']:
  q=p/folder;r=load(q/'receipt.json');assert r['validated']and r['exit_code']==0
  assert r['binary_sha256']==art[r['variant']]['binary_sha256']
  assert r['actual_cpu_affinity']=='14'and r['placement']['membind_policy_observed'];numa_checks+=1
  for file,key in [('stdout.json','stdout_sha256'),('stderr.log','stderr_sha256'),('perf-stat.csv','perf_stat_sha256'),('samples.txt','samples_sha256'),('perf.data','perf_data_sha256'),('stacks.txt','stacks_sha256')]:
   if key in r:assert sha(q/file)==r[key],(q,file);hashes+=1
  for e in r.get('perf_stat',{}).values():assert e['value']is not None and e['pcnt_running']==100.0,(q,e);events+=1
  if r['kind']=='profile':
   n=r['perf_record_counts'];assert not any(n.get(k,0)for k in ['LOST','LOST_SAMPLES','THROTTLE','UNTHROTTLE']);assert n['SAMPLE']>0
   if name=='hardware-v1':profiles+=1;samples+=n['SAMPLE']
  if (q/'jit-capture.json').exists():
   for code in load(q/'jit-capture.json'):assert sha(q/code['file'])==code['sha256'];hashes+=1
  if r['kind']!='kernel':assert r['storage_provenance']['files']['log']['st_dev']==expected_dev,(q,'wrong storage device');storage_checks+=1
  if r.get('prepare'):
   x=r['prepare'];assert x['exit_code']==0 and x['actual']['cpu_affinity']=='14'and x['actual']['membind_policy_observed']
   assert sha(q/'prepare.json')==x['stdout_sha256'];assert sha(q/'prepare.stderr')==x['stderr_sha256']
 counts[name]=len(rows)
spec=importlib.util.spec_from_file_location('snapshot_validation',S/'validate.py');v=importlib.util.module_from_spec(spec);spec.loader.exec_module(v)
sc=0
for stage,expected in [('smoke',80),('timing',70),('counts',32)]:
 p=C/'snapshot-v1'/stage;comp=load(p/'completion.json');assert comp['ok']and comp['count']==expected
 for folder in comp['cases']:
  q=C/'snapshot-v1'/folder;r=load(q/'receipt.json');raw=load(q/'stdout.json')
  assert r['validated']and r['exit_code']==0 and r['actual_cpu_affinity']=='14'and r['orchestrator_affinity']==[2]
  assert r['placement']['membind_policy_observed'];numa_checks+=1
  assert r['storage_provenance']['files']['log']['st_dev']==expected_dev;storage_checks+=1
  assert r['binary_sha256']==b['snapshot_build']['observe'if r['cohort']['observe']else'bare']['sha256'];v.validate_native(raw,r['cohort']);sc+=1
# Independent validation of the matched fixed/duration and PMU side experiment.
freq=load(C/'frequency-v1/completion.json');assert freq['ok']and freq['count']==48
from validate import validate_native
fc=0
for folder in freq['cases']:
 q=C/'frequency-v1'/folder;r=load(q/'receipt.json');z=r['condition'];a=art[z['variant']]
 assert r['validated']and r['exit_code']==0 and r['actual_cpu_affinity']=='14'and r['placement']['membind_policy_observed']
 assert r['binary_sha256_before']==a['binary_sha256']==r['binary_sha256_after']
 for file,key in [('stdout.json','stdout_sha256'),('stderr.log','stderr_sha256')]:assert sha(q/file)==r[key];hashes+=1
 raw=load(q/'stdout.json');driver=validate_native(raw,a['addressing'],a['visibility'],'scalar_precast',65536,16 if z['mode']=='fixed'else None)
 assert driver==r['driver']and r['derived']['gets']==driver['gets']
 assert r['derived']['wall_ns_per_get']==driver['elapsed_ns']/driver['gets']
 assert r['storage_provenance']['files']['log']['st_dev']==expected_dev;storage_checks+=1;numa_checks+=1
 if z['perf_stat']:
  assert sha(q/'perf-stat.csv')==r['perf_stat_sha256'];hashes+=1
  for event in ['cycles:u','ref-cycles:u','instructions:u']:
   e=r['perf_stat'][event];assert e['value']>0 and e['pcnt_running']==100.0;events+=1
  assert r['derived']['cycles_per_ref_cycle']==r['perf_stat']['cycles:u']['value']/r['perf_stat']['ref-cycles:u']['value']
 fc+=1
assert fc==48
result=dict(ok=True,host=start['hostname'],main_qualified_cases=sum(n for k,n in counts.items()if k not in ['smoke-v1','pilot-v1']),main_campaigns=counts,snapshot_cases=sc,frequency_diagnostic_cases=fc,final_binary_hashes=12,compiled_source_files=len(load(C/'build-v5/sources.json')),verified_raw_hashes=hashes,unmultiplexed_event_rows=events,profiles=profiles,profile_samples=samples,lost_throttled=0,verified_numa_placements=numa_checks,verified_optane_case_placements=storage_checks,source_commit=b['base_commit'],runtime_source_inventory_sha256=sha(C/'build-v5/sources.json'),build_sha256=sha(C/'build-v5/build.json'),backend=start['backend'],effective_file_dax=start['statx_witness']['effective_dax'])
assert result['main_qualified_cases']==723 and sc==182
(C/'verification.json').write_text(json.dumps(result,indent=2)+'\n');print(json.dumps(result,indent=2))
