#!/usr/bin/env python3
"""Run, or revalidate saved, profile rejection and precise RPC failure checks."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
HERE=Path(__file__).resolve().parent
CACHE=Path('/home/shisoft/.cache/wasmtime-cxl-failures/qemu')
CASES=[('smp',['--smp','2']),('kvm',['--accel','kvm']),
       ('shm',['--transport','shm']),('read-disconnect',['--disconnect-op','0']),
       ('write-disconnect',['--disconnect-op','1']),('read-error',['--fault','read']),
       ('write-error',['--fault','store']),('writeback-error',['--fault','writeback'])]
GUARD='CXL_PERSIST_STRICT=1 requires single-vCPU TCG, one Type3 device, explicit TCP, fixed capacity, no GFAM'

def save(path,results):
 temporary=path.with_suffix('.json.tmp')
 temporary.write_text(json.dumps(results,indent=2)+'\n')
 os.replace(temporary,path)

def validate(name,log):
 artifact=Path(log.read_text().splitlines()[0])
 result=json.loads((artifact/'result.json').read_text())
 launch=json.loads((artifact/'launch.json').read_text())
 serial=(artifact/'serial.log').read_text()
 frames=json.loads((artifact/'wire.json').read_text())
 opcode={'read-disconnect':0,'write-disconnect':1,'read-error':0,'write-error':1,'writeback-error':14}.get(name)
 if opcode is None:
  expected='invalid accelerator kvm' if name=='kvm' else GUARD
  reason=next((line for line in serial.splitlines() if expected in line),'')
  inputs=(launch['argv'][launch['argv'].index('-smp')+1]=='2' if name=='smp' else
          launch['profile']['CXL_TRANSPORT_MODE']=='shm' if name=='shm' else
          launch['argv'][launch['argv'].index('-accel')+1]=='kvm')
  matched=bool(reason) and not frames and inputs
 else:
  expected=f'RPC failed closed op={opcode} dpa=0x0 '
  expected+='transport=-1 status=0' if name.endswith('disconnect') else 'transport=0 status=1'
  reason=next((line for line in serial.splitlines() if expected in line),'')
  matched=bool(reason) and bool(frames) and frames[-1]['op']==opcode
  if name=='write-disconnect':
   # The first write is severed before forwarding to the authority. No local
   # image write, later writeback/fence, or probe success may follow.
   events=[json.loads(line) for line in (artifact/'events.jsonl').read_text().splitlines()]
   matched=matched and not any(e['operation'] in {'store','writeback'} for e in events)
   with (artifact/'pmem').open('rb') as backing:matched=matched and backing.read(192)==bytes(192)
 passed=matched and result['passed'] and result['returncode']==1 and 'CXL_NATIVE_BYTES_PASS' not in serial
 return dict(case=name,passed=passed,artifact=str(artifact),expected_reason=expected,
             observed_reason=reason,returncode=result['returncode'],log=log.name)

def main():
 parser=argparse.ArgumentParser(description=__doc__)
 parser.add_argument('--recheck',type=Path,help='validate raw artifacts from an existing qualification directory')
 args=parser.parse_args()
 out=args.recheck or Path(tempfile.mkdtemp(prefix='qualification-',dir=CACHE))
 results=[]
 for name,options in CASES:
  log=out/(name+'.log')
  if not args.recheck:
   with log.open('w') as stream:
    subprocess.run([sys.executable,str(HERE/'native_harness.py'),*options],stdout=stream,stderr=subprocess.STDOUT)
  try:record=validate(name,log)
  except (OSError,ValueError,IndexError,KeyError) as error:record=dict(case=name,passed=False,error=str(error))
  results.append(record);save(out/'result.json',results)
  print(name,'PASS' if record['passed'] else 'FAIL',flush=True)
 save(CACHE/'qualification.json',results)
 print(out,flush=True)
 return 0 if len(results)==8 and all(r['passed'] for r in results) else 1
if __name__=='__main__':sys.exit(main())
