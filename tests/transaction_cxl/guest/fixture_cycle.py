#!/usr/bin/env python3
"""Cold-recover the production Wasmtime fixture through strict fsdax/service cuts."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
sys.dont_write_bytecode=True
from native_cycle import setup, control


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--baseline',required=True)
    p.add_argument('--qemu',default='/home/shisoft/.cache/wasmtime-cxl-failures/qemu/build/qemu-system-x86_64')
    p.add_argument('--qemu-arg',action='append',default=[])
    p.add_argument('--initrd')
    p.add_argument('--kernel-image')
    p.add_argument('--timeout',type=int,default=300)
    p.add_argument('--gc-only',action='store_true',help='start from a previously cold-read42 application baseline')
    p.add_argument('--durable-image',help='import the prior service durable image and its .lsa instead of QEMU backing')
    p.add_argument('--application-baseline',action='store_true',help='baseline already contains stock-seeded application; qualify update/GC only')
    p.add_argument('--through',choices=['seed','update','gc'],default='update')
    a=p.parse_args()
    baseline=setup.cache_path(a.baseline)
    meta=json.loads((baseline/'launch.json').read_text())
    baseline_serial=(baseline/'serial.log').read_text()
    if a.application_baseline:
        required_ack='ACK action=read value=42' if a.gc_only else 'ACK action=seed value=41'
        if required_ack not in baseline_serial or 'CXL_GUEST_PASS' not in baseline_serial:
            p.error('application baseline requires clean seed41 PASS')
        if a.through=='seed': p.error('seed is already bootstrapped')
    elif meta['mode']!='prepare' or 'BASELINE_ACK_STABLE' not in baseline_serial:
        p.error('requires clean prepare baseline')
    root=Path(tempfile.mkdtemp(prefix='fixture-cuts-',dir=setup.CACHE)); print(root,flush=True)
    report={'scope':'actual Wasmtime production file-backed store on strict CXL fsdax; imported filesystem baseline',
            'baseline':str(baseline),'application_seed_stock_imported':a.application_baseline,'recovery_mount':'rw,dax=always; journal/log repair permitted','actions':{}}
    service=None; guest=None
    try:
        source=dict(meta['backing'])
        if a.durable_image:
            image=setup.cache_path(a.durable_image)
            source={'pmem':str(image),'lsa':str(image.with_suffix('.lsa'))}
        for src,dst in [('pmem','pmem'),('lsa','lsa'),('pmem','durable'),('lsa','durable.lsa')]:
            subprocess.run(['cp','--sparse=always',source[src],str(root/dst)],check=True)
        env=dict(os.environ,PYTHONPATH=str(setup.HERE.parent))
        with (root/'service.log').open('w') as log:
            service=subprocess.Popen([sys.executable,'-m','sim.server','--image',str(root/'durable'),
                '--capacity','536870912','--control',str(root/'control.sock'),'--trace',str(root/'events.jsonl'),
                '--port','0'],env=env,stdout=log,stderr=subprocess.STDOUT)
        deadline=time.monotonic()+30
        while not (root/'service.log').read_text().strip():
            if service.poll() is not None or time.monotonic()>deadline: raise RuntimeError('service start')
            time.sleep(.1)
        port=json.loads((root/'service.log').read_text().splitlines()[0])['port']
        os.environ.update(CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(port))
        def boot(action,folder,hold):
            argv=['start','--qemu',a.qemu,'--mode','fenced' if hold else 'recover',
                  '--fixture-action',action,'--vcpus','1','--pmem',str(root/'pmem'),
                  '--lsa',str(root/'lsa'),'--run-dir',str(root/folder)]
            for extra in a.qemu_arg: argv+=['--qemu-arg='+extra]
            if a.initrd: argv+=['--initrd',a.initrd]
            if a.kernel_image: argv+=['--kernel-image',a.kernel_image]
            if hold: argv+=['--hold','--fixture-hold']
            return setup.start(setup.parser().parse_args(argv))
        for action in (['gc'] if a.gc_only else ['update','gc'] if a.application_baseline else ['seed','update','gc']):
            guest=boot(action,action,True)
            guest.wait_for('WAITING_FOR_GO',a.timeout)
            status=control(root/'control.sock',{'operation':'status'})
            (root/(action+'-armed.json')).write_text(json.dumps(status,indent=2))
            guest.go()
            value=41 if action=='seed' else 42
            guest.wait_for(f'ACK action={action} value={value}',a.timeout)
            guest.qmp('stop')
            status=control(root/'control.sock',{'operation':'status'})
            counters=status['result']['counters']
            if not all(counters.get(key,0)>0 for key in ['store','writeback','fence','persist-unit']):
                raise RuntimeError('native service activity absent; refusing stock-file fallback claim')
            (root/(action+'-before-cut.json')).write_text(json.dumps(status,indent=2))
            guest.cut()
            for op in ['powercut','restart']:
                reply=control(root/'control.sock',{'operation':op,'execution_stopped':True})
                (root/(action+'-'+op+'.json')).write_text(json.dumps(reply,indent=2))
            with (root/'durable').open('rb') as image:
                digest=hashlib.file_digest(image,'sha256').hexdigest()
            guest=boot('read',action+'-recover',False)
            guest.wait_for(f'ACK action=read value={value}',a.timeout)
            guest.wait_for('CXL_GUEST_PASS',a.timeout)
            if guest.proc.wait(timeout=15)!=0: raise RuntimeError('fixture recover exit')
            final_status=control(root/'control.sock',{'operation':'status'})
            (root/(action+'-after-recovery.json')).write_text(json.dumps(final_status,indent=2))
            report['actions'][action]={'ack':value,'cold_recovered':value,'passed':True,
                'before_cut_counters':status['result']['counters'],'after_recovery_counters':final_status['result']['counters'],
                'durable_sha256_after_cut':digest}
            print('RECOVERED',action,value,flush=True)
            if action==a.through: break
        report['passed']=True; return 0
    except Exception as error:
        report['passed']=False; report['error']=str(error); return 1
    finally:
        if guest is not None and guest.proc.poll() is None: guest.cut()
        if service is not None and service.poll() is None: service.terminate(); service.wait(timeout=15)
        (root/'report.json').write_text(json.dumps(report,indent=2)); print(json.dumps(report,indent=2))


if __name__=='__main__': raise SystemExit(main())
