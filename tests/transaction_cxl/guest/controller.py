#!/usr/bin/env python3
"""One format, two isolated power cuts. Service hooks own durable-shadow semantics."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode=True
spec=importlib.util.spec_from_file_location('guest_setup',Path(__file__).resolve().parents[1]/'setup.py')
setup=importlib.util.module_from_spec(spec)
spec.loader.exec_module(setup)
BASE='0x1111111111111111'
NEW='0x2222222222222222'


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--qemu',required=True)
    p.add_argument('--functional-stock',action='store_true',help='exercise controller only; never persistence proof')
    p.add_argument('--hook',help='JSON argv for service adapter, invoked with STAGE CASE; no shell')
    p.add_argument('--plan',action='store_true')
    p.add_argument('--timeout',type=int,default=180)
    a=p.parse_args()
    stages=['baseline-snapshot','case-reset','arm','before-cut','powercut-restore','verify']
    if a.plan:
        print(json.dumps({'stages':stages,'cases':{'dirty':BASE,'fenced':NEW},
                          'service_ops':{'write':1,'read':0,'writeback':14,'fence':5},
                          'required_service_size':536870912},indent=2)); return 0
    if not a.functional_stock:
        if not a.hook: p.error('persistence run requires --hook for service lifecycle + trace verification')
        if os.environ.get('CXL_PERSIST_STRICT')!='1': p.error('requires CXL_PERSIST_STRICT=1')
    root=Path(tempfile.mkdtemp(prefix='cuts-',dir=setup.CACHE))
    report={'scope':'functional stock only' if a.functional_stock else 'service verification required',
            'directory':str(root),'cases':{}}
    def hook(stage,case,guest=None):
        if not a.hook: return
        env=dict(os.environ,CXL_GUEST_SUITE=str(root),CXL_GUEST_CASE=case,
                 CXL_GUEST_RUN=str(guest.out) if guest else '',
                 CXL_GUEST_BASELINE=str(root/'prepare'),
                 CXL_GUEST_EXPECT=BASE if case=='dirty' else NEW)
        with (root/(case+'-'+stage+'.log')).open('w') as log:
            subprocess.run([*json.loads(a.hook),stage,case],env=env,stdout=log,stderr=subprocess.STDOUT,check=True)
    def boot(mode,folder,backing=None,value=None,hold=False):
        argv=['start','--qemu',a.qemu,'--vcpus','1','--mode',mode,'--run-dir',str(folder)]
        if mode=='prepare': argv+=['--fresh']
        if backing: argv+=['--pmem',str(backing/'pmem'),'--lsa',str(backing/'lsa')]
        if value: argv+=['--value',value]
        if hold: argv+=['--hold']
        return setup.start(setup.parser().parse_args(argv))
    def clean(guest):
        guest.wait_for('CXL_GUEST_PASS',a.timeout)
        if guest.proc.wait(timeout=15)!=0: raise RuntimeError('guest nonzero exit')
    guest=None
    try:
        guest=boot('prepare',root/'prepare',value=BASE)
        clean(guest)
        hook('baseline-snapshot','prepare',guest)
        for mode in ['dirty','fenced']:
            storage=root/(mode+'-storage'); storage.mkdir()
            for name in ['pmem','lsa']: subprocess.run(['cp','--sparse=always',str(root/'prepare'/name),str(storage/name)],check=True)
            # Adapter restores its independent durable baseline here, before boot.
            hook('case-reset',mode)
            guest=boot(mode,root/mode,storage,NEW,True)
            guest.wait_for('WAITING_FOR_GO',a.timeout)
            hook('arm',mode,guest)
            guest.go()
            guest.wait_for('READY mode='+mode,a.timeout)
            stop=guest.qmp('stop')
            (guest.out/'stop.json').write_text(json.dumps(stop,indent=2))
            hook('before-cut',mode,guest)
            guest.cut()
            # Adapter must power-cut the service and restore durable bytes before boot.
            hook('powercut-restore',mode,guest)
            guest=boot('recover',root/(mode+'-recover'),storage,
                       None if a.functional_stock else (BASE if mode=='dirty' else NEW))
            clean(guest)
            hook('verify',mode,guest)
            serial=(guest.out/'serial.log').read_text()
            values=[line for line in serial.splitlines() if line.startswith('RECOVER_VALUE=')]
            report['cases'][mode]={'passed':True,'recovery':values,
                                   'persistence_proof':not a.functional_stock}
        report['passed']=True
        return 0
    except Exception as error:
        report['passed']=False; report['error']=str(error)
        return 1
    finally:
        if guest is not None and guest.proc.poll() is None: guest.cut()
        (root/'report.json').write_text(json.dumps(report,indent=2))
        print(json.dumps(report,indent=2))


if __name__=='__main__': raise SystemExit(main())
