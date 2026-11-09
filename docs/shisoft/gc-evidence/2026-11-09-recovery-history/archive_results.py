from pathlib import Path
import json,gzip,hashlib,subprocess
out=Path(__file__).parent
root=Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
dest=root/'docs/shisoft/gc-evidence/2026-11-09-recovery-history'
dest.mkdir(parents=True,exist_ok=True)
sha=lambda b:hashlib.sha256(b).hexdigest()
files={}
def save(name,data):
 (dest/name).write_bytes(data);files[name]=sha(data)
runs=[json.loads(line) for line in (out/'runs.jsonl').read_text().splitlines()]
for r in runs:
 b=(out/(r['label']+'.log')).read_bytes();assert sha(b)==r['log_sha256']
 save(r['label']+'.log.gz',gzip.compress(b,mtime=0))
for name in ['run_check.py','run_matrix.py','bind_sources.py','archive_results.py','matrix-launches.jsonl','verify_evidence.py','summarize_results.py','write_report.py','report-template.md','update_checklist.py','unsampled-pilot-stop.json','audit-before-sampling.py.gz']:
 save(name,(out/name).read_bytes())
for name in ['audit_interruption.py','audit_interruption_tests.py','interruption.md']:
 save(name,(root/'tests/transaction_gc_measurements'/name).read_bytes())
for p in sorted(out.glob('*.jsonl')):
 if p.name in ['runs.jsonl','matrix-launches.jsonl','verify_evidence.py','summarize_results.py','write_report.py','report-template.md','update_checklist.py','unsampled-pilot-stop.json','audit-before-sampling.py.gz']:continue
 save(p.name+'.gz',gzip.compress(p.read_bytes(),mtime=0))
for p in sorted(out.glob('*-audit.*')):
 if p.suffix=='.log':
  save(p.name+'.gz',gzip.compress(p.read_bytes(),mtime=0))
  (dest/p.name).unlink(missing_ok=True)
 elif p.suffix in ['.json','.md']:save(p.name,p.read_bytes())
for p in sorted(out.glob('*-negative-controls.log')):save(p.name,p.read_bytes())
validation=[]
for label in ['full-mvcc-final','full-default-final','interleaved-mvcc-sampled','exclusive-mvcc-sampled','exclusive-default-sampled']:
 p=out/(label+'-compiled-sources.json');b=json.loads(p.read_text())
 for name,h in b['compiled_inputs'].items():
  q=Path(name);q=q if q.is_absolute() else root/q
  assert sha(q.read_bytes())==h,(label,name)
 save(p.name,p.read_bytes())
 validation.append({'label':label,'binary_sha256':b['binary_sha256'],'compiled_input_count':b['compiled_input_count'],'all_current_inputs_match':True})
assert validation[0]['binary_sha256']==validation[2]['binary_sha256']==validation[3]['binary_sha256']
assert validation[1]['binary_sha256']==validation[4]['binary_sha256']
matrices=[]
for label in ['exclusive-default-sampled','exclusive-mvcc-sampled','interleaved-mvcc-sampled']:
 p=out/(label+'.jsonl');rows=[json.loads(s) for s in p.read_text().splitlines()]
 assert rows[-1]=={'record':'complete','format':'transaction-gc-interruption-v3'}
 audit=json.loads((out/(label+'-audit.json')).read_text());assert audit['audit']=='PASS'
 cuts=[]
 for r in rows:
  if r['record']!='batch_cut':continue
  before=r['before']['history'];after=r['snapshot']['history']
  assert before['records']['selected_closure']==after['records']['selected_closure']
  cuts.append({'case':r['label']['case'],'restart':r['label']['restart'],'selected_closure_unchanged':True,'raw_tail_delta':after['physical']['extent_tail_bytes']-before['physical']['extent_tail_bytes'],'unreferenced_record_bytes_delta':after['records']['unreferenced_images']['record_bytes']-before['records']['unreferenced_images']['record_bytes'],'unreferenced_records_delta':after['records']['unreferenced_images']['records']-before['records']['unreferenced_images']['records']})
 matrices.append({'label':label,'ledger_sha256':sha(p.read_bytes()),'settings':rows[0],'audit_file':label+'-audit.json','record_counts':audit['record_counts'],'batch_history_deltas':cuts})
negative_log=out/'interleaved-mvcc-sampled-negative-controls.log'
assert 'Ran 16 tests' in negative_log.read_text() and '\nOK\n' in negative_log.read_text()
negative={'tests':16,'exit_code':0,'source_ledger':'interleaved-mvcc-sampled.jsonl.gz','source_ledger_sha256':sha((out/'interleaved-mvcc-sampled.jsonl').read_bytes()),'command':['python3','audit_interruption_tests.py','interleaved-mvcc-sampled.jsonl'],'log':'interleaved-mvcc-sampled-negative-controls.log','log_sha256':sha(negative_log.read_bytes()),'auditor_sha256':sha((root/'tests/transaction_gc_measurements/audit_interruption.py').read_bytes()),'tests_sha256':sha((root/'tests/transaction_gc_measurements/audit_interruption_tests.py').read_bytes())}
record={'date':'2026-11-09','runs':runs,'negative_controls':negative,'matrices':matrices,'final_source_validation':validation,'qualification':'Finite single-Store host-boundary workloads, actual fresh ext4 mapped files, process exits and injected native I/O errors. Exact validated PGC record categories and selected metadata closure; unknown residual and other protection closure kept separate. Recovery reads are default-off thread-scoped addressed GC-record retrievals before CRC, deduped by full reference within each open; exclude observer/oracle scans after open. Not all application replay or repeated tracing, device traffic, hardware power cuts, TB-scale, hard latency/resource bounds or release throughput. Failed development smoke fixtures retained and excluded from final qualification. Test-only observations do not change persistent protocol; prior finite model evidence remains separate.'}
save('runs.json',(json.dumps(record,indent=2)+'\n').encode())
save('index.json',(json.dumps({'files_sha256':files,'source_head_at_validation':subprocess.check_output(['git','rev-parse','HEAD'],cwd=root,text=True).strip()},indent=2)+'\n').encode())
print('Archived',len(runs),'runs and',len(files),'files to',dest)
