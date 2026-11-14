#!/usr/bin/env python3
"""Cold reboot CXL instruction oracle: kill/reap, service cut/restart, new QEMU."""
import json, os, pathlib, socket, struct, subprocess as sp, sys, tempfile, time
sys.dont_write_bytecode=True
from native_harness import BASE, CACHE, HERE
OLD=0x0102030405060708
NEW=0xaabbccddeeff0011
SECOND=0x112200ffeeddccbb

def control(path,operation,**kwargs):
 with socket.socket(socket.AF_UNIX) as client:
  client.settimeout(10);client.connect(str(path))
  client.sendall((json.dumps(dict(operation=operation,**kwargs))+'\n').encode())
  result=json.loads(client.makefile('r').readline())
  if not result['ok']:raise RuntimeError(result)
  return result['result']

def wait_marker(proc,path,marker,timeout=90):
 deadline=time.monotonic()+timeout
 while time.monotonic()<deadline:
  if marker in path.read_text():return True
  if proc.poll() is not None:return False
  time.sleep(.05)
 raise TimeoutError(str(path)+' '+marker)

def main():
 # Also rebuilds the raw-byte probe/initramfs, checks wire counts, and establishes
 # baseline words through actual CLWB/SFENCE before the clean guest shutdown.
 setup=sp.check_output([sys.executable,str(HERE/'native_harness.py')],text=True)
 print(setup,flush=True)
 baseline=pathlib.Path(setup.splitlines()[0]); launch=json.loads((baseline/'launch.json').read_text())
 suite=pathlib.Path(tempfile.mkdtemp(prefix='crash-',dir=CACHE));print(suite,flush=True)
 results=[]
 cases=[('unflushed','write-unflushed',None,False,(OLD,0)),
        ('clwb-undrained','write-clwb',None,False,(OLD,0)),
        ('clwb-drained','write-clwb',None,True,(NEW,SECOND)),
        ('fenced','write-fenced',None,False,(NEW,SECOND)),
        ('fence-before','write-fenced','before',False,(OLD,0)),
        ('fence-during','write-fenced','during',False,(NEW,0)),
        ('fence-after','write-fenced','after',False,(NEW,SECOND))]
 for name,mode,timing,drain,expected in cases:
  out=suite/name;out.mkdir();print(name,flush=True)
  for file in ['durable','durable.lsa','pmem','lsa']:
   sp.run(['cp','--reflink=auto','--sparse=always',str(baseline/file),str(out/file)],check=True)
  service=None;guest=None
  try:
   with (out/'service.log').open('w') as log:
    env=os.environ.copy();env['PYTHONDONTWRITEBYTECODE']='1';env['PYTHONPATH']=str(BASE)
    service=sp.Popen([sys.executable,'-m','sim.server','--image',str(out/'durable'),'--capacity','536870912','--control',str(out/'control.sock'),'--trace',str(out/'events.jsonl'),'--port','0'],env=env,stdout=log,stderr=sp.STDOUT)
   for _ in range(600):
    text=(out/'service.log').read_text()
    if text.strip():break
    if service.poll() is not None:raise RuntimeError(f'service exited {service.returncode}: {text}')
    time.sleep(.05)
   port=json.loads(text.splitlines()[0])['port']
   env.update(launch['profile']);env['CXL_MEMSIM_PORT']=str(port)
   cmd=[arg.replace(str(baseline)+'/pmem',str(out)+'/pmem').replace(str(baseline)+'/lsa',str(out)+'/lsa') for arg in launch['argv']]
   append=cmd.index('-append')+1;original_append=cmd[append]
   cmd[append]=original_append+' cxl_mode='+mode
   with (out/'writer.log').open('w') as log:
    guest=sp.Popen(cmd,env=env,stdin=sp.PIPE,stdout=log,stderr=sp.STDOUT)
   assert wait_marker(guest,out/'writer.log','CXL_NATIVE_WAIT'),(out/'writer.log').read_text()[-2000:]
   if timing:control(out/'control.sock','arm',fault=dict(operation='fence',timing=timing,units=1,action='error'))
   guest.stdin.write(b'G\n');guest.stdin.flush()
   held=wait_marker(guest,out/'writer.log','CXL_NATIVE_HOLD')
   if timing:
    guest.wait(timeout=20)
    assert guest.returncode==1 and not held
    assert 'RPC failed closed op=5' in (out/'writer.log').read_text()
   else:
    assert held
    if drain:
     status=control(out/'control.sock','status')
     for number in status['pending']:control(out/'control.sock','drain',request=int(number))
    guest.kill();guest.wait(timeout=10)
    assert guest.returncode==-9
   # Never announce execution_stopped until the exact guest process is reaped.
   control(out/'control.sock','powercut',execution_stopped=True)
   control(out/'control.sock','restart',execution_stopped=True)
   with (out/'durable').open('rb') as image:actual=struct.unpack('<QQ',image.read(16))
   assert actual==expected,(name,actual,expected)
   cmd[append]=original_append+f' cxl_mode=recover cxl_want0={expected[0]} cxl_want1={expected[1]}'
   with (out/'recover.log').open('w') as log:
    guest=sp.Popen(cmd,env=env,stdout=log,stderr=sp.STDOUT)
   guest.wait(timeout=90)
   assert guest.returncode==0 and 'CXL_NATIVE_RECOVER_PASS' in (out/'recover.log').read_text()
   events=[json.loads(line) for line in (out/'events.jsonl').read_text().splitlines()]
   assert sum(e['operation']=='powercut' for e in events)==1
   assert sum(e['operation']=='restart' for e in events)==1
   assert sum(e['operation']=='writeback' for e in events)==(0 if mode=='write-unflushed' else 1)
   record=dict(case=name,passed=True,durable=list(actual),expected=list(expected),recovery_new_process=True)
   (out/'result.json').write_text(json.dumps(record,indent=2));results.append(record)
  finally:
   for proc in [guest,service]:
    if proc and proc.poll() is None:proc.kill();proc.wait(timeout=10)
 (suite/'result.json').write_text(json.dumps(results,indent=2));print('PASS',suite,flush=True)
 return 0
if __name__=='__main__':sys.exit(main())
