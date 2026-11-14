#!/usr/bin/env python3
"""Cold-reboot exact masked NT acceptance; no per-fence GPF or cached promotion."""
import argparse,gzip,hashlib,json,os,pathlib,shutil,socket,socketserver,struct,subprocess as sp,sys,tempfile,threading,time
sys.dont_write_bytecode=True
from native_harness import BASE,CACHE,GUEST,HERE
from crash_harness import control,wait_marker
from health_harness import receive
CAPACITY=256*1024**2
SIZES=[8,16,16,16,4,8,16,16,16,32,32,32]
def expected_image():
    result=bytearray(8192)
    struct.pack_into('<Q',result,0,0xaabbccdd11223344)
    struct.pack_into('<Q',result,64,0x0506070801020304)
    struct.pack_into('<Q',result,128,0x1020304050607080)
    for i,size in enumerate(SIZES):result[256+i*64:256+i*64+size]=bytes((i*17+j+1)&255 for j in range(size))
    result[4096:4112]=b'NVDIMM_PFN_INFO\0'
    return result

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--case',choices=['all','cxl','generic','disconnect','unaligned','maskq','maskdqu','vmaskdqu'],default='all')
    args=parser.parse_args()
    out=pathlib.Path(tempfile.mkdtemp(prefix='nt-',dir=CACHE));print(out,flush=True)
    root=out/'root';shutil.copytree(GUEST/'root',root,symlinks=True)
    shutil.copyfile(HERE/'nt_init',root/'init');(root/'init').chmod(0o755)
    sp.run(['gcc','-static','-O2','-Wall','-o',str(root/'nt-probe'),str(HERE/'nt_probe.c')],check=True)
    listing=b'\0'.join(str(p.relative_to(root)).encode() for p in root.rglob('*'))+b'\0'
    archive=sp.check_output(['cpio','--null','-o','--format=newc','--quiet'],cwd=root,input=listing)
    initrd=out/'initramfs.gz';initrd.write_bytes(gzip.compress(archive));shutil.rmtree(root)
    binary=CACHE/'build/qemu-system-x86_64';results=[]
    for name in ['cxl','generic','disconnect','unaligned','maskq','maskdqu','vmaskdqu'] if args.case=='all' else [args.case]:
        case=out/name;case.mkdir();frames=[];service=None;guest=None;proxy=None
        try:
            env=os.environ.copy();env.update(PYTHONDONTWRITEBYTECODE='1',PYTHONPATH=str(BASE))
            profile='generic' if name=='generic' else 'cxl'
            with (case/'service.log').open('w') as log:
                service=sp.Popen([sys.executable,'-m','sim.server','--profile',profile,'--image',str(case/'durable'),'--capacity',str(CAPACITY),'--control',str(case/'control.sock'),'--trace',str(case/'events.jsonl'),'--port','0'],env=env,stdout=log,stderr=sp.STDOUT)
            for _ in range(600):
                text=(case/'service.log').read_text()
                if text.strip():break
                if service.poll() is not None:raise RuntimeError(text)
                time.sleep(.1)
            service_port=json.loads(text.splitlines()[0])['port']
            class Proxy(socketserver.BaseRequestHandler):
                def handle(self):
                    with socket.create_connection(('127.0.0.1',service_port)) as remote:
                        while True:
                            packet=receive(self.request,105)
                            if packet is None:return
                            op,addr,size,context,value,expected,payload=struct.unpack('<BQQQQQ64s',packet)
                            frames.append(dict(op=op,addr=addr,size=size,context=context,value=value))
                            if name=='disconnect' and op==18:return
                            remote.sendall(packet);response=receive(remote,81)
                            if response is None:return
                            self.request.sendall(response)
            proxy=socketserver.ThreadingTCPServer(('127.0.0.1',0),Proxy);proxy.daemon_threads=True
            threading.Thread(target=proxy.serve_forever,daemon=True).start()
            env.update(CXL_PERSIST_PROFILE=profile,CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(proxy.server_address[1]))
            for file,size in [('pmem',CAPACITY),('lsa',2*1024**2)]:
                with (case/file).open('wb') as f:f.truncate(size)
            cmd=[str(binary),'-machine','q35,cxl=on','-accel','tcg,thread=single','-cpu','max,hypervisor=off','-m','1G','-smp','1','-display','none','-serial','stdio','-monitor','none','-no-reboot','-kernel',str(GUEST/'root/boot/vmlinuz-7.0.0-43-generic'),'-initrd',str(initrd),'-append','console=ttyS0 rdinit=/init panic=-1'+(' cxl_nt_mode='+name if name in {'unaligned','maskq','maskdqu','vmaskdqu'} else ''),'-object',f'memory-backend-file,id=pmem,mem-path={case}/pmem,size=256M,share=on','-object',f'memory-backend-file,id=lsa,mem-path={case}/lsa,size=2M,share=on','-device','pxb-cxl,bus_nr=12,bus=pcie.0,id=cxl.1','-device','cxl-rp,port=0,bus=cxl.1,id=root_port13,chassis=0,slot=2','-device','cxl-type3,bus=root_port13,persistent-memdev=pmem,lsa=lsa,id=cxl-pmem0,sn=1','-M','cxl-fmw.0.targets.0=cxl.1,cxl-fmw.0.size=1G']
            (case/'launch.json').write_text(json.dumps(dict(argv=cmd,profile=profile),indent=2))
            with (case/'writer.log').open('w') as log:guest=sp.Popen(cmd,env=env,stdout=log,stderr=sp.STDOUT)
            held=wait_marker(guest,case/'writer.log','CXL_NT_HOLD',120)
            if name=='cxl':
                assert held,(case/'writer.log').read_text()[-2500:]
                nts=[f for f in frames if f['op']==18]
                wanted=[(0,4),(4,4),(64,4),(68,4),(128,8)]+[(256+i*64,size) for i,size in enumerate(SIZES)]+[(4096,8),(4104,8)]
                assert [(f['addr'],f['size']) for f in nts]==wanted,nts
                assert not any(f['op'] in {14,17} for f in frames),'NT acceptance emitted CLWB or normal GPF'
                assert all(f['context']==0 for f in frames)
                status=control(case/'control.sock','status');assert not status['pending']
                guest.kill();guest.wait(timeout=10);assert guest.returncode==-9
                control(case/'control.sock','powercut',execution_stopped=True,gpf=True)
                control(case/'control.sock','restart',execution_stopped=True)
                with (case/'durable').open('rb') as image:actual=image.read(8192)
                assert actual==expected_image(),'masked NT image mismatch; cached neighbor promotion or loss'
                cmd[cmd.index('-append')+1]='console=ttyS0 rdinit=/init panic=-1 cxl_nt_mode=recover'
                with (case/'recover.log').open('w') as log:guest=sp.Popen(cmd,env=env,stdout=log,stderr=sp.STDOUT)
                guest.wait(timeout=120)
                assert guest.returncode==0 and 'CXL_NT_RECOVER_PASS' in (case/'recover.log').read_text()
                record=dict(case=name,passed=True,nt_forms=14,nt_requests=len(nts),pfn_signature=actual[4096:4112].hex(),protected_cached_neighbors=False,cold_recovery=True)
            else:
                guest.wait(timeout=20);text=(case/'writer.log').read_text()
                reason={'generic':'RPC failed closed op=18 dpa=0x0 transport=0 status=1','disconnect':'RPC failed closed op=18 dpa=0x0 transport=-1 status=0','unaligned':'unsupported non-temporal alignment','maskq':'unsupported masked non-temporal store','maskdqu':'unsupported masked non-temporal store','vmaskdqu':'unsupported masked non-temporal store'}[name]
                assert not held and guest.returncode==1 and reason in text,text[-2000:]
                assert not any(f['op'] in {14,17} for f in frames)
                if name in {'maskq','maskdqu','vmaskdqu'}:
                    assert 'CXL_NT_MASKED_RAM_PASS' in text
                    assert not any(f['op'] in {1,18} for f in frames),'masked CXL store occurred before rejection'
                    with (case/'pmem').open('rb') as image:assert image.read(8192)==bytes(8192)
                with (case/'durable').open('rb') as image:assert image.read(8192)==bytes(8192)
                record=dict(case=name,passed=True,expected_reason=reason,returncode=guest.returncode)
            (case/'wire.json').write_text(json.dumps(frames,indent=2));results.append(record)
            (out/'result.json').write_text(json.dumps(dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),cases=results),indent=2));print(name,'PASS',flush=True)
        finally:
            if proxy:proxy.shutdown();proxy.server_close()
            for proc in [guest,service]:
                if proc and proc.poll() is None:proc.kill();proc.wait(timeout=10)
    print('PASS',out,flush=True)
if __name__=='__main__':main()
