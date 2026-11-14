from pathlib import Path
import json,subprocess,time,os
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113')
pid=json.loads((C/'campaign-pid.json').read_text())['pid']
while True:
 p=Path(f'/proc/{pid}/stat')
 if not p.exists()or p.read_text().split()[2]=='Z':break
 time.sleep(5)
assert (C/'campaign-complete.json').exists(),'campaign failed; preserve failure and do not qualify'
b=json.loads((C/'build-v5/build.json').read_text());m=json.loads((C/'campaign-start.json').read_text())
env=dict(os.environ,WASMTIME_READ_COST_ROOT=str(C/'src'),WASMTIME_READ_COST_CACHE=str(C),WASMTIME_READ_COST_BUILD=str(C/'build-v5/build.json'),WASMTIME_READ_COST_DATA=m['data_base'],WASMTIME_READ_COST_CPU='14',WASMTIME_READ_COST_NUMA_NODE='0',WASMTIME_READ_COST_SOURCE_COMMIT=b['base_commit'])
jobs=[('frequency_optane.py','frequency.log',['--main-completion',str(C/'campaign-complete.json'),'--snapshot-completion',str(C/'snapshot-v1/summary.json')]),('verify_optane.py','verification.log',[]),('profile_optane.py','profile-analysis.log',[]),('archive_optane.py','archive.log',[])]
for script,log,args in jobs:
 with (C/log).open('wb')as out:r=subprocess.run(['numactl','--all','--physcpubind=2','--membind=0','python3',str(C/script),*args],env=env,stdout=out,stderr=subprocess.STDOUT)
 assert r.returncode==0,(script,(C/log).read_text()[-5000:])
(C/'analysis-complete.json').write_text(json.dumps(dict(ok=True,finished=time.time()))+'\n');print('ALL EVIDENCE QUALIFIED',flush=True)
