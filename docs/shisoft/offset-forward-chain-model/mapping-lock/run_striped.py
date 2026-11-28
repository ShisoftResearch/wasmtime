#!/usr/bin/env python3
# TLC runs of StripedMappingCell.tla; writes striped_receipt.json.
import hashlib,json,subprocess
from pathlib import Path
here=Path(__file__).resolve().parent
jar=Path('/home/shisoft/.cache/wasmtime-gc-tlc/retained-cut-stream-final-2026-11-04/tla2tools.jar')
sha=lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
runs=[('striped_safe',0,'No error has been found'),
      ('striped_safe_reads_exclusive',0,'No error has been found'),
      ('striped_safe_hashed',0,'No error has been found'),
      ('striped_bad_first_only',12,'Invariant NoRace is violated'),
      ('striped_bad_symmetric_wait',11,'Deadlock reached'),
      ('striped_witness_disjoint',12,'Invariant WitnessDisjointCopies is violated'),
      ('striped_witness_shared_cell',12,'Invariant WitnessSharedCell is violated'),
      ('striped_witness_shared_read',12,'Invariant WitnessSharedRead is violated')]
inputs=[here/'StripedMappingCell.tla',here/'run_striped.py']+[here/(n+'.cfg') for n,_,_ in runs]
r={'inputs':{p.name:sha(p) for p in inputs},'jar_sha256':sha(jar),'runs':[]}
for name,expect,text in runs:
    cmd=['java','-Xmx1g','-cp',str(jar),'tlc2.TLC','-workers','1','-seed','1','-config',name+'.cfg','-metadir',name+'.states','StripedMappingCell.tla']
    proc=subprocess.run(cmd,cwd=here,capture_output=True,text=True,timeout=600)
    log=here/(name+'.log');log.write_text(proc.stdout+proc.stderr)
    ok=proc.returncode==expect and text in proc.stdout
    stats=[l for l in proc.stdout.splitlines() if 'distinct states found' in l]
    r['runs'].append({'config':name,'exit':proc.returncode,'expected_exit':expect,'matched':ok,'states':stats[-1] if stats else '','log_sha256':sha(log)})
    print(name,proc.returncode,ok,stats[-1] if stats else '')
import shutil; [shutil.rmtree(here/(n+'.states'),ignore_errors=True) for n,_,_ in runs]; (here/'striped_receipt.json').write_text(json.dumps(r,indent=2)+'\n')
assert all(x['matched'] for x in r['runs'])
