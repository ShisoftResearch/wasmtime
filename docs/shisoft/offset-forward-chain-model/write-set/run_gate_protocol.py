#!/usr/bin/env python3
# TLC runs of GateProtocol.tla (gp_*.cfg); writes receipt_gate_protocol.json. gp_safe_* must pass,
# gp_bad_* must violate their named invariant, gp_witness_* must reach their witness.
import hashlib,json,re,shutil,subprocess,sys
from pathlib import Path
here=Path(__file__).resolve().parent
jar=Path('/home/shisoft/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar')
sha=lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
cfgs=sorted(here.glob('gp_*.cfg')) if len(sys.argv)<2 else [here/(n+'.cfg') for n in sys.argv[1:]]
r={'inputs':{p.name:sha(p) for p in [here/'GateProtocol.tla',here/'run_gate_protocol.py',*sorted(here.glob('gp_*.cfg'))]},'jar_sha256':sha(jar),'runs':[]}
for cfg in cfgs:
    name=cfg.stem; inv=re.search(r'^INVARIANT (\w+)',cfg.read_text(),re.M).group(1)
    expect=(0,'No error has been found') if name.startswith('gp_safe') else (12,f'Invariant {inv} is violated')
    cmd=['java','-XX:+UseParallelGC','-Xmx8g','-cp',str(jar),'tlc2.TLC','-workers','8','-seed','1','-config',cfg.name,'-metadir',name+'.states','GateProtocol.tla']
    proc=subprocess.run(cmd,cwd=here,capture_output=True,text=True,timeout=7200)
    log=here/(name+'.log'); log.write_text(proc.stdout+proc.stderr)
    ok=proc.returncode==expect[0] and expect[1] in proc.stdout
    stats=[l for l in proc.stdout.splitlines() if 'distinct states found' in l]
    r['runs'].append({'config':name,'invariant':inv,'exit':proc.returncode,'expected_exit':expect[0],'matched':ok,'states':stats[-1] if stats else '','log_sha256':sha(log)})
    print(name,proc.returncode,ok,stats[-1] if stats else '',flush=True)
    shutil.rmtree(here/(name+'.states'),ignore_errors=True)
if len(sys.argv)<2:
    (here/'receipt_gate_protocol.json').write_text(json.dumps(r,indent=2)+'\n')
assert all(x['matched'] for x in r['runs'])
