#!/usr/bin/env python3
import hashlib,json,re,subprocess,shlex,sys
from pathlib import Path
here=Path(__file__).resolve().parent
jar=Path('/home/shisoft/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar')
sha=lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
inputs=[here/'PublicationOverlap.tla',here/'run.py',*sorted((here/'cfg').glob('*.cfg'))]
r={'inputs':{str(p.relative_to(here)):sha(p) for p in inputs},'jar_sha256':sha(jar),'runs':[]}
for cfg in sorted((here/'cfg').glob('*.cfg')):
 name=cfg.stem
 inv=None if name in {'safe','old-no-overlap'} else ('WitnessAbsent' if name.startswith('witness-') else re.search(r'INVARIANTS (\w+)',cfg.read_text()).group(1))
 cmd=['java','-Xmx1g','-cp',str(jar),'tlc2.TLC','-workers','1','-seed','1','-config',str(cfg.relative_to(here)),'-metadir',name+'.states','PublicationOverlap.tla']
 proc=subprocess.run(cmd,cwd=here,capture_output=True,text=True,timeout=120)
 log=here/(name+'.log');log.write_text(proc.stdout+proc.stderr)
 counts=re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue',proc.stdout)
 ok=(proc.returncode==0 and 'No error has been found' in proc.stdout and counts and counts[3]=='0') if inv is None else (proc.returncode==12 and f'Invariant {inv} is violated' in proc.stdout)
 r['runs'].append({'case':name,'command':shlex.join(cmd),'cwd':str(here),'exit':proc.returncode,'expected_invariant':inv,'matched':bool(ok),'generated':int(counts[1].replace(',','')) if counts else None,'distinct':int(counts[2].replace(',','')) if counts else None,'queue':int(counts[3].replace(',','')) if counts else None,'log_sha256':sha(log)})
 (here/'receipt.json').write_text(json.dumps(r,indent=2)+'\n')
 print(name,proc.returncode,bool(ok),'distinct',r['runs'][-1]['distinct'],flush=True)
r['all_matched']=all(x['matched'] for x in r['runs'])
(here/'receipt.json').write_text(json.dumps(r,indent=2)+'\n')
sys.exit(0 if r['all_matched'] else 1)
