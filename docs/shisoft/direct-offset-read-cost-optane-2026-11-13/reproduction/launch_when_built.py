from pathlib import Path
import subprocess,time,json,os
C=Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113')
pid=json.loads((C/'build-pid.json').read_text())['pid']
while True:
 p=Path(f'/proc/{pid}/stat')
 if not p.exists()or p.read_text().split()[2]=='Z':break
 time.sleep(5)
b=json.loads((C/'build-v5/build.json').read_text());assert b['complete'],'build failed; do not benchmark'
# Build stopped; one orchestrator serializes all measurement phases.
with(C/'campaign.log').open('wb')as log:
 p=subprocess.Popen(['numactl','--physcpubind=2','--membind=0','python3',str(C/'run_optane.py')],stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.STDOUT,start_new_session=True)
(C/'campaign-pid.json').write_text(json.dumps(dict(pid=p.pid))+'\n');print('CAMPAIGN PID',p.pid,flush=True)
