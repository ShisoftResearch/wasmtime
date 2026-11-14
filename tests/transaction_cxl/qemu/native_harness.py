#!/usr/bin/env python3
"""Run real x86 instruction bytes on Linux CXL mappings against the shadow service.
Requires the guest worker's setup.py build artifacts; writes only QEMU cache.
"""
import argparse, gzip, json, os, pathlib, shutil, socket, socketserver, struct, subprocess as sp, sys, tempfile, threading, time
HERE=pathlib.Path(__file__).resolve().parent
BASE=HERE.parent; CACHE=pathlib.Path('/home/shisoft/.cache/wasmtime-cxl-failures/qemu')
GUEST=pathlib.Path('/home/shisoft/.cache/wasmtime-cxl-failures/guest')
def main():
 parser=argparse.ArgumentParser(description=__doc__)
 parser.add_argument('--fault',choices=['read','store','writeback','fence'])
 parser.add_argument('--disconnect-op',type=int,choices=[0,1,5,14])
 parser.add_argument('--smp',type=int,default=1)
 parser.add_argument('--accel',choices=['tcg','kvm'],default='tcg')
 parser.add_argument('--transport',default='tcp')
 args=parser.parse_args()
 out=pathlib.Path(tempfile.mkdtemp(prefix='native-',dir=CACHE));print(out,flush=True)
 root=out/'root';shutil.copytree(GUEST/'root',root,symlinks=True)
 shutil.copyfile(HERE/'native_init',root/'init');(root/'init').chmod(0o755)
 sp.run(['gcc','-static','-O2','-Wall','-o',str(root/'native-probe'),str(HERE/'native_probe.c')],check=True)
 listing=b'\0'.join(str(p.relative_to(root)).encode() for p in root.rglob('*'))+b'\0'
 archive=sp.check_output(['cpio','--null','-o','--format=newc','--quiet'],cwd=root,input=listing)
 initrd=out/'initramfs.gz';initrd.write_bytes(gzip.compress(archive));shutil.rmtree(root)
 service=None; qemu=None
 try:
  service_log=(out/'service.log').open('w')
  env=os.environ.copy();env['PYTHONDONTWRITEBYTECODE']='1';env['PYTHONPATH']=str(BASE)
  service=sp.Popen([sys.executable,'-m','sim.server','--image',str(out/'durable'),'--capacity','536870912','--control',str(out/'control.sock'),'--trace',str(out/'events.jsonl'),'--port','0'],env=env,stdout=service_log,stderr=sp.STDOUT)
  for _ in range(600):
   text=(out/'service.log').read_text()
   if text.strip(): break
   if service.poll() is not None:raise RuntimeError(text)
   time.sleep(.1)
  port=json.loads(text.splitlines()[0])['port']
  if args.fault:
   with socket.socket(socket.AF_UNIX) as control:
    control.connect(str(out/'control.sock'))
    control.sendall((json.dumps(dict(operation='arm',fault=dict(operation=args.fault)))+'\n').encode())
    reply=json.loads(control.makefile('r').readline());assert reply['ok'],reply
  # Record actual native frames, and optionally disconnect at a precise opcode.
  service_port=port; frames=[]
  def receive(sock,n):
   data=b''
   while len(data)<n:
    chunk=sock.recv(n-len(data))
    if not chunk:return None
    data+=chunk
   return data
  class Proxy(socketserver.BaseRequestHandler):
   def handle(self):
    with socket.create_connection(('127.0.0.1',service_port)) as remote:
     while True:
      request=receive(self.request,105)
      if request is None:return
      op,addr,size,context,value,expected,payload=struct.unpack('<BQQQQQ64s',request)
      frames.append(dict(op=op,addr=addr,size=size,context=context))
      if op==args.disconnect_op:return
      remote.sendall(request);response=receive(remote,81)
      if response is None:return
      self.request.sendall(response)
  proxy=socketserver.ThreadingTCPServer(('127.0.0.1',0),Proxy)
  proxy.daemon_threads=True
  threading.Thread(target=proxy.serve_forever,daemon=True).start()
  port=proxy.server_address[1]
  for name,size in [('pmem',512*1024**2),('lsa',2*1024**2)]:
   with (out/name).open('wb') as f:f.truncate(size)
  binary=CACHE/'build/qemu-system-x86_64'
  cmd=[str(binary),'-machine','q35,cxl=on','-accel','tcg,thread=single' if args.accel=='tcg' else 'kvm','-cpu','max,hypervisor=off','-m','1G','-smp',str(args.smp),'-display','none','-serial','stdio','-monitor','none','-no-reboot','-kernel',str(GUEST/'root/boot/vmlinuz-7.0.0-43-generic'),'-initrd',str(initrd),'-append','console=ttyS0 rdinit=/init panic=-1','-object',f'memory-backend-file,id=pmem,mem-path={out}/pmem,size=512M,share=on','-object',f'memory-backend-file,id=lsa,mem-path={out}/lsa,size=2M,share=on','-device','pxb-cxl,bus_nr=12,bus=pcie.0,id=cxl.1','-device','cxl-rp,port=0,bus=cxl.1,id=root_port13,chassis=0,slot=2','-device','cxl-type3,bus=root_port13,persistent-memdev=pmem,lsa=lsa,id=cxl-pmem0,sn=1','-M','cxl-fmw.0.targets.0=cxl.1,cxl-fmw.0.size=1G']
  env.update(CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE=args.transport,CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(port))
  (out/'launch.json').write_text(json.dumps(dict(argv=cmd,profile={k:v for k,v in env.items() if k.startswith('CXL_')}),indent=2))
  with (out/'serial.log').open('w') as log:
   qemu=sp.Popen(cmd,env=env,stdout=log,stderr=sp.STDOUT)
   qemu.wait(timeout=240)
  serial=(out/'serial.log').read_text()
  expected_failure=args.fault or args.disconnect_op is not None or args.smp!=1 or args.accel!='tcg' or args.transport!='tcp'
  if expected_failure:
   reason='invalid accelerator kvm' if args.accel=='kvm' else 'CXL_PERSIST_STRICT=1 requires single-vCPU TCG'
   if args.fault or args.disconnect_op is not None:
    reason='RPC failed closed'
   passed=qemu.returncode==1 and 'CXL_NATIVE_BYTES_PASS' not in serial and reason in serial
   expected_op=args.disconnect_op if args.disconnect_op is not None else dict(read=0,store=1,writeback=14,fence=5).get(args.fault)
   if expected_op is not None:
    passed=passed and bool(frames) and frames[-1]['op']==expected_op and f'RPC failed closed op={expected_op} ' in serial
  else:
   passed=qemu.returncode==0 and 'CXL_NATIVE_BYTES_PASS' in serial and 'CXL_NATIVE_FAIL' not in serial
   events=[json.loads(line) for line in (out/'events.jsonl').read_text().splitlines()]
   wbs=[e for e in events if e['operation']=='writeback']
   # Exactly four CXL writebacks: all three RAM flush instructions must be absent.
   passed=passed and [(e['offset'],e['size']) for e in wbs]==[(0,64),(64,64),(128,64),(0,64)]
   with (out/'durable').open('rb') as durable:
    contents=durable.read(192)
   passed=passed and [struct.unpack_from('<Q',contents,i)[0] for i in [0,64,128]]==[0x0102030405060708,0x1122334455667788,0xfedcba9876543210]
   passed=passed and all(frame['context']==0 for frame in frames)
   passed=passed and [frame['addr'] for frame in frames if frame['op']==14]==[0,64,128,0]
   counts={op:sum(frame['op']==op for frame in frames) for op in [0,1,5,14]}
   passed=passed and counts[0]==5 and counts[1]==4 and counts[14]==4 and counts[5]>=5
   passed=passed and sum(e['operation']=='persist-unit' for e in events)==32
   (out/'counts.json').write_text(json.dumps(counts,indent=2))
  (out/'wire.json').write_text(json.dumps(frames,indent=2))
  proxy.shutdown();proxy.server_close()
  (out/'result.json').write_text(json.dumps(dict(passed=passed,returncode=qemu.returncode),indent=2))
  print('PASS' if passed else 'FAIL',out,flush=True)
  return 0 if passed else 1
 finally:
  for proc in [qemu,service]:
   if proc and proc.poll() is None:proc.terminate();proc.wait(timeout=10)
if __name__=='__main__':sys.exit(main())
