#!/usr/bin/env python3
"""Inject saturated/out-of-range native HEALTH replies; require pre-DSN refusal."""
import hashlib,json,os,pathlib,socketserver,struct,subprocess as sp,sys,tempfile,threading,uuid
sys.dont_write_bytecode=True
from native_harness import CACHE
from health_harness import receive

def main():
    out=pathlib.Path(tempfile.mkdtemp(prefix='health-boundary-',dir=CACHE))
    launch=max(CACHE.glob('health-*/original/launch.json'),key=lambda p:p.stat().st_mtime)
    template=json.loads(launch.read_text())['argv'];original=launch.parent
    records=[]
    for count in [2**32-1,2**32,2**64-1]:
        case=out/str(count);case.mkdir();frames=[]
        for name,size in [('pmem',256*1024**2),('lsa',2*1024**2)]:
            with (case/name).open('wb') as f:f.truncate(size)
        class Server(socketserver.BaseRequestHandler):
            def handle(self):
                while True:
                    raw=receive(self.request,105)
                    if raw is None:return
                    op,addr,size,context,value,expected,payload=struct.unpack('<BQQQQQ64s',raw)
                    frames.append(dict(op=op,value=value))
                    data=struct.pack('<QB16s',count,0,uuid.UUID('12345678-1234-5678-9012-123456789abc').bytes)
                    self.request.sendall(struct.pack('<BQQ64s',0,0,0,data.ljust(64,b'\0')))
        server=socketserver.ThreadingTCPServer(('127.0.0.1',0),Server);server.daemon_threads=True
        threading.Thread(target=server.serve_forever,daemon=True).start()
        try:
            cmd=[arg.replace(str(original)+'/pmem',str(case)+'/pmem').replace(str(original)+'/lsa',str(case)+'/lsa') for arg in template]
            env=os.environ.copy();env.update(CXL_PERSIST_PROFILE='cxl',CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(server.server_address[1]))
            with (case/'qemu.log').open('w') as log:result=sp.run(cmd,env=env,stdout=log,stderr=sp.STDOUT,timeout=20)
            text=(case/'qemu.log').read_text();reason='CXL persistence: invalid health response or image identity changed'
            passed=result.returncode==1 and reason in text and frames==[dict(op=15,value=0)] and 'health identity bound' not in text
            record=dict(dsc=count,passed=passed,returncode=result.returncode,expected_reason=reason,frames=frames)
            records.append(record);(case/'result.json').write_text(json.dumps(record,indent=2))
            assert passed,record
        finally:server.shutdown();server.server_close()
    result=dict(binary_sha256=hashlib.sha256((CACHE/'build/qemu-system-x86_64').read_bytes()).hexdigest(),cases=records)
    (out/'result.json').write_text(json.dumps(result,indent=2));print('PASS',out,flush=True)
if __name__=='__main__':main()
