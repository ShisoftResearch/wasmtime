"""Verify archived bytes and reproduce all completed v3 matrix audits."""
from pathlib import Path
import gzip,hashlib,importlib.util,json,sys,tempfile
root=Path(__file__).parent
sha=lambda b:hashlib.sha256(b).hexdigest()
index=json.loads((root/'index.json').read_text())
assert {p.name for p in root.iterdir() if p.is_file()}==set(index['files_sha256'])|{'index.json'}
for name,digest in index['files_sha256'].items():assert sha((root/name).read_bytes())==digest,name
run=json.loads((root/'runs.json').read_text())
for r in run['runs']:
 assert sha(gzip.decompress((root/(r['label']+'.log.gz')).read_bytes()))==r['log_sha256']
n=run['negative_controls']
assert n['tests']==16 and n['exit_code']==0
assert sha((root/n['log']).read_bytes())==n['log_sha256']
assert sha(gzip.decompress((root/n['source_ledger']).read_bytes()))==n['source_ledger_sha256']
assert sha((root/'audit_interruption.py').read_bytes())==n['auditor_sha256']
assert sha((root/'audit_interruption_tests.py').read_bytes())==n['tests_sha256']
spec=importlib.util.spec_from_file_location('archived_interruption_auditor',root/'audit_interruption.py')
auditor=importlib.util.module_from_spec(spec);spec.loader.exec_module(auditor)
with tempfile.TemporaryDirectory(prefix='gc-history-ledgers-') as directory:
 for m in run['matrices']:
  label=m['label'];raw=gzip.decompress((root/(label+'.jsonl.gz')).read_bytes())
  assert sha(raw)==m['ledger_sha256']
  p=Path(directory)/(label+'.jsonl');p.write_bytes(raw)
  actual=auditor.audit(p,require_cuts=True)
  expected=json.loads((root/(label+'-audit.json')).read_text())
  actual.pop('ledger');expected.pop('ledger');assert actual==expected,label
print('Verified',len(index['files_sha256']),'artifact hashes,',len(run['runs']),'original logs and reproduced',len(run['matrices']),'complete matrix audits.')
