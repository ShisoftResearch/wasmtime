"""Run the large benchmark from the exact earlier qualified binaries, without rebuilding."""
from pathlib import Path
import re,subprocess,tempfile,os,json,hashlib
HERE=Path(__file__).resolve().parent
TARGET=Path('/home/shisoft/.cache/wasmtime-other-component-modules/target')
report={'scope':'Qualified pre-alias-cache binaries; exact binary hashes below. final_pause_ns is a closing span including open F preparation, not a continuous admission closure.','cases':[]}
with tempfile.TemporaryDirectory(prefix='gc-pause-large-',dir=TARGET.parent) as temporary:
 for mode in ['table','offset']:
  source=HERE/f'final-qualification-logs/both-{mode}.log'
  binary=Path(re.search(r'Running unittests .* \((.*)\)',source.read_text())[1])
  digest=hashlib.sha256(binary.read_bytes()).hexdigest()
  cmd=[str(binary),'--test-threads=1','--ignored','--nocapture','parallel_gc_optimization_baseline']
  log=HERE/f'private-preparation-large-{mode}.log'
  print(mode,'running',flush=True)
  with log.open('w') as f:r=subprocess.run(cmd,stdout=f,stderr=subprocess.STDOUT,env=dict(os.environ,TMPDIR=temporary))
  unchanged=hashlib.sha256(binary.read_bytes()).hexdigest()==digest
  rows=[json.loads('{'+s.split('parallel_gc_optimization {',1)[1]) for s in log.read_text().splitlines() if 'parallel_gc_optimization {' in s]
  case=dict(profile=mode,command=cmd,exit_code=r.returncode,binary_sha256=digest,binary_unchanged=unchanged,qualified_log=str(source),log_sha256=hashlib.sha256(log.read_bytes()).hexdigest(),trials=len(rows))
  report['cases'].append(case)
  (HERE/'private-preparation-large-manifest.json').write_text(json.dumps(report,indent=2)+'\n')
  (HERE/f'private-preparation-large-{mode}.json').write_text(json.dumps(rows,indent=2)+'\n')
  print(mode,r.returncode,len(rows),flush=True)
  if r.returncode or not unchanged or len(rows)!=6:raise SystemExit(1)
