#!/usr/bin/env python3
"""Run existing fsdax baseline through strict patched QEMU and owned service API.
No service/model modifications. Baseline is explicitly imported, never formatted.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
sys.dont_write_bytecode=True
HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('setup',HERE.parent/'setup.py')
setup=importlib.util.module_from_spec(spec); spec.loader.exec_module(setup)
BASE='0x1111111111111111'; NEW='0x2222222222222222'


def control(path,command):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(30); sock.connect(str(path))
        sock.sendall((json.dumps(command)+'\n').encode())
        result=json.loads(sock.makefile().readline())
        if not result['ok']: raise RuntimeError(result)
        return result


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--baseline',required=True,help='existing prepare run with cleanly seeded pmem/lsa')
    p.add_argument('--qemu',default='/home/shisoft/.cache/wasmtime-cxl-failures/qemu/build/qemu-system-x86_64')
    p.add_argument('--case',choices=['dirty','fenced','both'],default='both')
    p.add_argument('--qemu-arg',action='append',default=[])
    p.add_argument('--initrd')
    p.add_argument('--kernel-image')
    p.add_argument('--timeout',type=int,default=300)
    a=p.parse_args()
    baseline=setup.cache_path(a.baseline)
    meta=json.loads((baseline/'launch.json').read_text())
    if meta['mode']!='prepare' or 'BASELINE_ACK_STABLE' not in (baseline/'serial.log').read_text():
        p.error('requires acknowledged prepare baseline')
    root=Path(tempfile.mkdtemp(prefix='native-cuts-',dir=setup.CACHE)); print(root,flush=True)
    report={'scope':'strict-native fsdax, independent durable shadow, stock-imported baseline',
            'baseline':str(baseline),'cases':{}}
    service=None; guest=None
    try:
        for mode in ['dirty','fenced'] if a.case=='both' else [a.case]:
            case=root/mode; case.mkdir()
            # Bootstrap the full clean filesystem once per case; no guest formats.
            for source,dest in [('pmem','pmem'),('lsa','lsa'),('pmem','durable'),('lsa','durable.lsa')]:
                subprocess.run(['cp','--sparse=always',meta['backing'][source],str(case/dest)],check=True)
            env=dict(os.environ,PYTHONPATH=str(HERE.parent))
            with (case/'service.log').open('w') as log:
                service=subprocess.Popen([sys.executable,'-m','sim.server','--image',str(case/'durable'),
                    '--capacity','536870912','--control',str(case/'control.sock'),
                    '--trace',str(case/'events.jsonl'),'--port','0'],env=env,stdout=log,stderr=subprocess.STDOUT)
            deadline=time.monotonic()+30
            while not (case/'service.log').read_text().strip():
                if service.poll() is not None or time.monotonic()>deadline: raise RuntimeError('service start')
                time.sleep(.1)
            port=json.loads((case/'service.log').read_text().splitlines()[0])['port']
            os.environ.update(CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',
                              CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(port))
            def boot(action,hold=False):
                argv=['start','--qemu',a.qemu,'--mode',action,'--vcpus','1',
                      '--pmem',str(case/'pmem'),'--lsa',str(case/'lsa'),
                      '--run-dir',str(case/action)]
                for extra in a.qemu_arg: argv+=['--qemu-arg='+extra]
                if a.initrd: argv+=['--initrd',a.initrd]
                if a.kernel_image: argv+=['--kernel-image',a.kernel_image]
                if hold: argv+=['--hold','--value',NEW]
                else: argv+=['--value',BASE if mode=='dirty' else NEW]
                return setup.start(setup.parser().parse_args(argv))
            guest=boot(mode,True)
            guest.wait_for('WAITING_FOR_GO',a.timeout)
            # Gate status is captured before release. No fault scheduling in setup.
            gate=control(case/'control.sock',{'operation':'status'})
            (case/'gate-status.json').write_text(json.dumps(gate,indent=2))
            trace_start=(case/'events.jsonl').stat().st_size
            (case/'cut-plan.json').write_text(json.dumps({'armed_after':'FILESYSTEM_READY','cut_after':'READY mode='+mode,'trace_start':trace_start}))
            guest.go(); guest.wait_for('READY mode='+mode,a.timeout)
            guest.qmp('stop'); guest.cut()
            with (case/'events.jsonl').open() as events:
                events.seek(trace_start)
                workload=[json.loads(line) for line in events if line.strip()]
            candidates=[e for e in workload if e.get('operation')=='store-unit' and e.get('data')=='2222222222222222']
            if len(candidates)!=1: raise RuntimeError('expected exactly one eight-byte workload store: '+str(candidates))
            offset=candidates[0]['offset']
            with (case/'durable').open('rb') as image:
                image.seek(offset); shadow_value='0x'+format(int.from_bytes(image.read(8),'little'),'016x')
            expected=BASE if mode=='dirty' else NEW
            if shadow_value!=expected: raise RuntimeError('shadow mismatch '+shadow_value+' expected '+expected)
            (case/'workload-events.json').write_text(json.dumps(workload,indent=2))
            (case/'shadow-word.json').write_text(json.dumps({'offset':offset,'value':shadow_value,'expected':expected},indent=2))
            for op in ['powercut','restart']:
                reply=control(case/'control.sock',{'operation':op,'execution_stopped':True})
                (case/(op+'.json')).write_text(json.dumps(reply,indent=2))
            guest=boot('recover')
            guest.wait_for('CXL_GUEST_PASS',a.timeout)
            if guest.proc.wait(timeout=15)!=0: raise RuntimeError('recover exit')
            status=control(case/'control.sock',{'operation':'status'})
            (case/'final-status.json').write_text(json.dumps(status,indent=2))
            serial=(guest.out/'serial.log').read_text()
            from evidence import summarize
            report['cases'][mode]={'passed':True,'value':[x for x in serial.splitlines() if x.startswith('RECOVER_VALUE=')],
                                   'service_evidence':summarize(case,BASE if mode=='dirty' else NEW)}
            service.terminate(); service.wait(timeout=15); service=None
        report['passed']=True
        return 0
    except Exception as error:
        report['passed']=False; report['error']=str(error); return 1
    finally:
        if guest is not None and guest.proc.poll() is None: guest.cut()
        if service is not None and service.poll() is None: service.terminate(); service.wait(timeout=15)
        (root/'report.json').write_text(json.dumps(report,indent=2)); print(json.dumps(report,indent=2))


if __name__=='__main__': raise SystemExit(main())
