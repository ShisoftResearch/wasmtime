#!/usr/bin/env python3
import hashlib,json,subprocess
from pathlib import Path
here=Path(__file__).resolve().parent
jar=Path('/home/shisoft/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar')
sha=lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
r={'inputs':{p.name:sha(p) for p in [here/'MappingCell.tla',here/'shared.cfg',here/'separate.cfg',here/'run.py']},'jar_sha256':sha(jar),'runs':[]}
for name,expect in [('shared',0),('separate',12)]:
 cmd=['java','-Xmx512m','-cp',str(jar),'tlc2.TLC','-workers','1','-seed','1','-config',name+'.cfg','-metadir',name+'.states','MappingCell.tla']
 proc=subprocess.run(cmd,cwd=here,capture_output=True,text=True,timeout=30)
 log=here/(name+'.log');log.write_text(proc.stdout+proc.stderr)
 ok=proc.returncode==expect and ('No error has been found' in proc.stdout if expect==0 else 'Invariant CoherentCell is violated' in proc.stdout)
 r['runs'].append({'command':cmd,'cwd':str(here),'exit':proc.returncode,'expected_exit':expect,'matched':ok,'log_sha256':sha(log)})
 print(name,proc.returncode,ok)
(here/'receipt.json').write_text(json.dumps(r,indent=2)+'\n')
assert all(x['matched'] for x in r['runs'])
