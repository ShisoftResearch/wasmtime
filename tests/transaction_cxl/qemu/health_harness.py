#!/usr/bin/env python3
"""Qualify standard CXL health through an unmodified Linux kernel and cold boots."""
import gzip, hashlib, json, os, pathlib, shutil, socket, socketserver, struct, subprocess as sp, sys, tempfile, threading, time, uuid
sys.dont_write_bytecode=True
from native_harness import BASE,CACHE,GUEST,HERE
from crash_harness import control,wait_marker
CAPACITY=256*1024**2

def receive(sock,n):
    data=b''
    while len(data)<n:
        part=sock.recv(n-len(data))
        if not part:return None
        data+=part
    return data

def main():
    out=pathlib.Path(tempfile.mkdtemp(prefix='health-',dir=CACHE));print(out,flush=True)
    root=out/'root';shutil.copytree(GUEST/'root',root,symlinks=True)
    shutil.copyfile(HERE/'health_init',root/'init');(root/'init').chmod(0o755)
    sp.run(['gcc','-static','-O2','-Wall','-o',str(root/'health-probe'),str(HERE/'health_probe.c')],check=True)
    listing=b'\0'.join(str(p.relative_to(root)).encode() for p in root.rglob('*'))+b'\0'
    archive=sp.check_output(['cpio','--null','-o','--format=newc','--quiet'],cwd=root,input=listing)
    initrd=out/'initramfs.gz';initrd.write_bytes(gzip.compress(archive));shutil.rmtree(root)
    binary=CACHE/'build/qemu-system-x86_64'
    metadata=dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),profile='cxl',capacity=CAPACITY)
    results=[]
    for image_name,cycles in [('original',['clean-first','failed-gpf','dsc-reboot','sticky-reboot']),('replacement',['new-identity'])]:
        image_dir=out/image_name;image_dir.mkdir()
        for name,size in [('pmem',CAPACITY),('lsa',2*1024**2)]:
            with (image_dir/name).open('wb') as f:f.truncate(size)
        service=None;guest=None;proxy=None;frames=[]
        try:
            env=os.environ.copy();env.update(PYTHONDONTWRITEBYTECODE='1',PYTHONPATH=str(BASE))
            with (image_dir/'service.log').open('w') as log:
                service=sp.Popen([sys.executable,'-m','sim.server','--profile','cxl','--image',str(image_dir/'durable'),'--capacity',str(CAPACITY),'--control',str(image_dir/'control.sock'),'--trace',str(image_dir/'events.jsonl'),'--port','0'],env=env,stdout=log,stderr=sp.STDOUT)
            for _ in range(600):
                text=(image_dir/'service.log').read_text()
                if text.strip():break
                if service.poll() is not None:raise RuntimeError(text)
                time.sleep(.1)
            service_port=json.loads(text.splitlines()[0])['port']
            health=control(image_dir/'control.sock','get_health')
            digest=hashlib.sha256(uuid.UUID(health['image_uuid']).bytes).digest()
            serial=(int.from_bytes(digest[:8],'little')&((1<<63)-1)) or 1
            class Proxy(socketserver.BaseRequestHandler):
                def handle(self):
                    with socket.create_connection(('127.0.0.1',service_port)) as remote:
                        while True:
                            packet=receive(self.request,105)
                            if packet is None:return
                            op,addr,size,context,value,expected,payload=struct.unpack('<BQQQQQ64s',packet)
                            frames.append(dict(op=op,addr=addr,size=size,context=context,value=value))
                            remote.sendall(packet);response=receive(remote,81)
                            if response is None:return
                            self.request.sendall(response)
            proxy=socketserver.ThreadingTCPServer(('127.0.0.1',0),Proxy);proxy.daemon_threads=True
            threading.Thread(target=proxy.serve_forever,daemon=True).start()
            env.update(CXL_PERSIST_PROFILE='cxl',CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(proxy.server_address[1]))
            cmd=[str(binary),'-machine','q35,cxl=on','-accel','tcg,thread=single','-cpu','max,hypervisor=off','-m','1G','-smp','1','-display','none','-serial','stdio','-monitor','none','-no-reboot','-kernel',str(GUEST/'root/boot/vmlinuz-7.0.0-43-generic'),'-initrd',str(initrd),'-append','console=ttyS0 rdinit=/init panic=-1','-object',f'memory-backend-file,id=pmem,mem-path={image_dir}/pmem,size=256M,share=on','-object',f'memory-backend-file,id=lsa,mem-path={image_dir}/lsa,size=2M,share=on','-device','pxb-cxl,bus_nr=12,bus=pcie.0,id=cxl.1','-device','cxl-rp,port=0,bus=cxl.1,id=root_port13,chassis=0,slot=2','-device','cxl-type3,bus=root_port13,persistent-memdev=pmem,lsa=lsa,id=cxl-pmem0,sn=1','-M','cxl-fmw.0.targets.0=cxl.1,cxl-fmw.0.size=1G']
            (image_dir/'launch.json').write_text(json.dumps(dict(argv=cmd,profile={k:v for k,v in env.items() if k.startswith('CXL_')},health_uuid=health['image_uuid'],expected_serial=serial),indent=2))
            for cycle in cycles:
                start=len(frames);log_path=image_dir/(cycle+'.log')
                with log_path.open('w') as log:guest=sp.Popen(cmd,env=env,stdin=sp.PIPE,stdout=log,stderr=sp.STDOUT)
                assert wait_marker(guest,log_path,'CXL_HEALTH_OBSERVED',120),log_path.read_text()[-3000:]
                observed=json.loads(next(line.split('CXL_HEALTH_OBSERVED ',1)[1] for line in log_path.read_text().splitlines() if 'CXL_HEALTH_OBSERVED ' in line))
                expected_dsc=1 if cycle in {'dsc-reboot','sticky-reboot'} else 0
                assert observed['id']==serial and observed['dsc']==expected_dsc and observed['state']==1,observed
                assert any(f['op']==16 and f['value']==1 for f in frames[start:]),'Linux did not arm through SET_SHUTDOWN_STATE'
                assert not any(f['op']==17 for f in frames[start:]),'normal GPF before shutdown'
                if cycle=='failed-gpf':
                    guest.kill();guest.wait(timeout=10);assert guest.returncode==-9
                    assert not any(f['op']==17 for f in frames[start:]),'SIGKILL synthesized normal GPF'
                    health=control(image_dir/'control.sock','powercut',execution_stopped=True,gpf=False,units=0)['health']
                    control(image_dir/'control.sock','restart',execution_stopped=True)
                    assert health['dsc']==1 and health['failed']
                else:
                    guest.stdin.write(b'S\n');guest.stdin.flush();guest.wait(timeout=60)
                    assert guest.returncode==0 and 'CXL_HEALTH_NORMAL_SHUTDOWN' in log_path.read_text()
                    assert sum(f['op']==17 for f in frames[start:])==1,'normal GPF must occur exactly once at shutdown'
                    health=control(image_dir/'control.sock','get_health')
                    assert not health['armed'] and health['dsc']==expected_dsc,health
                record=dict(cycle=cycle,passed=True,observed=observed,health=health,returncode=guest.returncode)
                results.append(record);(out/'result.json').write_text(json.dumps(dict(metadata=metadata,cases=results),indent=2));print(cycle,'PASS',flush=True)
            (image_dir/'wire.json').write_text(json.dumps(frames,indent=2))
        finally:
            if proxy:proxy.shutdown();proxy.server_close()
            for proc in [guest,service]:
                if proc and proc.poll() is None:proc.kill();proc.wait(timeout=10)
    assert results[0]['observed']['id']!=results[-1]['observed']['id'],'replacement health image retained identity'
    print('PASS',out,flush=True)
if __name__=='__main__':main()
