from pathlib import Path
import os,json,subprocess,sys,time,hashlib
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113');R=C/'src';D=R/'experiments/transaction-components/offset-read-cost';S=R/'experiments/transaction-components/offset-read-snapshot'
def save(p,v):p.write_text(json.dumps(v,indent=2)+'\n')
def load(p):return json.loads(p.read_text())
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
b=load(C/'build-v5/build.json');assert b['complete']
assert load(C/'timing-v1/completion.json')['count']==380
assert load(C/'counts-v1/completion.json')['count']==76
start=load(C/'campaign-start.json');data=Path(start['data_base'])
env=dict(os.environ,WASMTIME_READ_COST_ROOT=str(R),WASMTIME_READ_COST_CACHE=str(C),WASMTIME_READ_COST_BUILD=str(C/'build-v5/build.json'),WASMTIME_READ_COST_DATA=str(data),WASMTIME_READ_COST_CPU='14',WASMTIME_READ_COST_NUMA_NODE='0',WASMTIME_READ_COST_SOURCE_COMMIT=b['base_commit'])
os.environ.update(env);sys.path.insert(0,str(D));import measure
q=C/'development-user-callchains-v1';q.mkdir(exist_ok=False)
for name in ['hardware-v1','hardware-v1.log','campaign.log','analysis.log','analysis-pid.json']:
 p=C/name
 if p.exists():p.rename(q/name)
p=data/'hardware-v1'
if p.exists():p.rename(data/'development-user-callchains-v1-hardware')
# stdout is already the new resume.log, preserving original failed campaign log.
def run(cmd,log):
 with log.open('wb')as out:p=subprocess.run(cmd,cwd=R,env=env,stdout=out,stderr=subprocess.STDOUT)
 assert p.returncode==0,(str(log),log.read_text()[-6000:])
for mode in ['hardware','kernels','perturbation']:
 print('CAMPAIGN',mode,flush=True);run(['python3',str(D/'measure.py'),mode,'--output',str(C/(mode+'-v1'))],C/(mode+'-v1.log'))
# Counts with the exact long scalar cohorts used for endpoint timing.
matched=measure.Campaign(C/'counts-matched-v1',b)
for cohort in [dict(case='scalar_precast',history=64,iterations=65536,calls=16),dict(case='scalar_precast',history=64,iterations=65536,calls=16,phase='recover',temperature='first'),dict(case='scalar_cast',history=64,iterations=32768,calls=8)]:
 for vis in ['single','mvcc']:
  for address in ['offset','table']:matched.run('counts',f'{address}-{vis}-observe',cohort)
matched.finish()
for stage in ['smoke','timing','counts']:
 print('SNAPSHOT',stage,flush=True);run(['python3',str(S/'campaign.py'),str(C/'snapshot-v1'),stage,'--build-dir',str(C/'snapshot-v1/build-v2')],C/('snapshot-'+stage+'.log'))
run(['python3',str(S/'campaign.py'),str(C/'snapshot-v1'),'summary'],C/'snapshot-summary.log')
for mode,folder in [('timing','timing-summary'),('counts','count-summary'),('hardware','hardware-summary'),('kernels','kernel-summary'),('perturbation','perturbation-summary'),('counts-matched','count-matched-summary')]:run(['python3',str(D/'summarize.py'),str(C/(mode+'-v1')),'--output-dir',str(C/folder)],C/(folder+'.log'))
save(C/'campaign-complete.json',dict(ok=True,finished=time.time(),data_base=str(data),count=723,main_qualified_cases=723,main_smoke_cases=105,pilot_cases=2,snapshot_cases=182,metadata_sha256=sha(C/'campaign-start.json')))
print('COMPLETE',flush=True)
