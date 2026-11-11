from pathlib import Path
import subprocess, tempfile, tomllib, os, json, hashlib
p=Path('/home/shisoft/.cache/wasmtime-other-component-modules/target')
default=tomllib.loads(Path('crates/wasmtime/Cargo.toml').read_text())['features']['default']
base=[x for x in default if not x.startswith('transaction-cc-')]
policies=['nowait-abort','optimistic-validation','strict-2pl','timestamp-ordering','wait-die','wound-wait']
filters=['closing_preparation','single_version_tblock_commit_conflicts','tblock_non_conflict_commit_failure','optimistic_validation_disjoint_tfunc','transaction_cc_']
root=Path('experiments/transaction-components/concurrent-gc/pause-reduction/qualification/cc')
root.mkdir(parents=True,exist_ok=True)
results=[]
with tempfile.TemporaryDirectory(prefix='gc-pause-cc-',dir=p.parent) as d:
 for policy in policies:
  cmd=['cargo','test','--offline','--locked','-j4','--target-dir',str(p),'-p','wasmtime','--no-default-features','--features',','.join(base+['transaction-gc-parallel','transaction-cc-'+policy]),'--lib','--','--test-threads=4',*filters]
  log=Path('/tmp/gc-pause-cc-'+policy+'.log')
  print(policy,'running',flush=True)
  with log.open('w') as f:r=subprocess.run(cmd,stdout=f,stderr=subprocess.STDOUT,env=dict(os.environ,TMPDIR=d))
  summary=[x for x in log.read_text().splitlines() if x.startswith('test result:') or x.startswith('error') or 'FAILED' in x]
  print(policy,r.returncode,summary[-4:],flush=True)
  results.append(dict(policy=policy,command=cmd,exit_code=r.returncode,summary=summary,log=str(log),log_sha256=hashlib.sha256(log.read_bytes()).hexdigest()))
  (root/'results.json').write_text(json.dumps(results,indent=2)+'\n')
  if r.returncode:raise SystemExit(r.returncode)
