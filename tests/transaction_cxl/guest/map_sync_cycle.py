#!/usr/bin/env python3
"""Qualify actual native VM_SYNC mappings in a fresh app on a closed CXL image.
Preserve the entire source's UUID/DSC/LSA; never reopen its old application.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import time
sys.dont_write_bytecode=True
from native_cycle import setup, control


def sha(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream,'sha256').hexdigest()


def old_app_hashes(image, output):
    """Read-only filesystem view from the actual PFN dataoff, not a guessed offset."""
    output.mkdir()
    with image.open('rb') as source:
        source.seek(4096)
        header=source.read(4096)
        if header[:16]!=b'NVDIMM_PFN_INFO\0': raise RuntimeError('missing source PFN header')
        dataoff=struct.unpack_from('<Q',header,56)[0]
        if dataoff<8192 or dataoff>=image.stat().st_size or dataoff%4096:
            raise RuntimeError('invalid PFN filesystem data offset')
        source.seek(dataoff)
        view=output/'fs-view'
        with view.open('wb') as dest:
            pos=0
            while block:=source.read(1024**2):
                if block.strip(b'\0'): dest.seek(pos);dest.write(block)
                pos+=len(block)
            dest.truncate(pos)
    result={'pfn_dataoff':dataoff,'files':{}}
    for name in ['log','log.module']:
        target=output/name
        with (output/(name+'.debugfs.log')).open('w') as log:
            subprocess.run(['debugfs','-R',f'dump /cxl/store/{name} {target}',str(view)],
                           stdout=log,stderr=subprocess.STDOUT,check=True)
        if not target.is_file(): raise RuntimeError('old app file missing: '+name)
        result['files'][name]={'sha256':sha(target),'bytes':target.stat().st_size}
    return result


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--snapshot',required=True,help='closed P5 run directory with durable, durable.lsa, durable.health.json')
    p.add_argument('--qemu',required=True)
    p.add_argument('--initrd',required=True)
    p.add_argument('--kernel-image',required=True)
    p.add_argument('--qemu-arg',action='append',default=[])
    p.add_argument('--store-dir',default='/mnt/cxl/map-sync')
    p.add_argument('--output-root',required=True)
    p.add_argument('--timeout',type=int,default=600)
    a=p.parse_args()
    if a.store_dir!='/mnt/cxl/map-sync':p.error('this bounded runner creates only /mnt/cxl/map-sync')
    source=setup.cache_path(a.snapshot)
    health=json.loads((source/'durable.health.json').read_text())
    if health.get('armed') is not False: p.error('source must be closed and unarmed; do not synthesize clean health')
    if health.get('dsc')!=1 or health.get('failed') is not True:
        p.error('expected preserved P5 DSC1 history; never reset/rebaseline source health')
    parent=setup.cache_path(a.output_root);parent.mkdir(parents=True,exist_ok=True)
    root=Path(tempfile.mkdtemp(prefix='s-',dir=parent));print(root,flush=True)
    report={'scope':'fresh native CxlPmem application on whole closed P5 snapshot; actual self-smaps VM_SYNC proof',
            'source':str(source),'source_health':health,'store_dir':a.store_dir,'actions':{},
            'old_application_reopened':False,'health_bootstrapped_or_reset':False,
            'initial_provisioning_crash_durability_qualified':False}
    service=None;guest=None
    try:
        source_hashes={}
        for name in ['durable','durable.lsa','durable.health.json']:
            source_hashes[name]=sha(source/name)
            subprocess.run(['cp','--sparse=always',str(source/name),str(root/name)],check=True)
            if sha(root/name)!=source_hashes[name]: raise RuntimeError('snapshot copy changed: '+name)
        for name in source_hashes:
            if sha(source/name)!=source_hashes[name]: raise RuntimeError('source changed while copying')
        report['whole_snapshot_sha256']=source_hashes
        before=old_app_hashes(root/'durable',root/'old-before')
        report['old_app_before']=before
        env=dict(os.environ,PYTHONPATH=str(setup.HERE.parent))
        server=[sys.executable,'-m','sim.server','--profile','cxl','--image',str(root/'durable'),
                '--capacity','536870912','--control',str(root/'control.sock'),
                '--trace',str(root/'events.jsonl'),'--port','0']
        report['service_command']=server # Deliberately NO initialize/bootstrap option.
        with (root/'service.log').open('w') as log:
            service=subprocess.Popen(server,env=env,stdout=log,stderr=subprocess.STDOUT)
        deadline=time.monotonic()+30
        while not (root/'service.log').read_text().strip():
            if service.poll() is not None or time.monotonic()>deadline: raise RuntimeError('service start')
            time.sleep(.1)
        announced=json.loads((root/'service.log').read_text().splitlines()[0])
        if announced.get('profile')!='cxl' or announced['health']['image_uuid']!=health['image_uuid'] or announced['health']['dsc']!=1:
            raise RuntimeError('preserved authority identity/counter changed')
        os.environ.update(CXL_PERSIST_PROFILE='cxl',CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',
                          CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(announced['port']))
        # Backing files are address-space storage only; strict transport's media is authority.
        for src,dest in [('durable','pmem'),('durable.lsa','lsa')]:
            subprocess.run(['cp','--sparse=always',str(root/src),str(root/dest)],check=True)
        for action,value in [('seed',41),('update',42),('gc',42),('read',42)]:
            hold=action!='read'
            kernel=['console=ttyS0','rdinit=/init','panic=-1','cxl.mode='+('fenced' if hold else 'recover'),
                    'cxl.fixture='+action,'cxl.backend=cxl','cxl.store_dir='+a.store_dir]
            if hold:kernel+=['cxl.hold=1','cxl.fixture_hold=1']
            argv=['start','--qemu',a.qemu,'--mode','fenced' if hold else 'recover','--fixture-action',action,
                  '--vcpus','1','--pmem',str(root/'pmem'),'--lsa',str(root/'lsa'),'--run-dir',str(root/action),
                  '--initrd',a.initrd,'--kernel-image',a.kernel_image]
            if hold:argv+=['--hold','--fixture-hold']
            for extra in a.qemu_arg:argv+=['--qemu-arg='+extra]
            argv+=['--qemu-arg=-append','--qemu-arg='+' '.join(kernel)]
            guest=setup.start(setup.parser().parse_args(argv));deadline=time.monotonic()+a.timeout
            def wait(marker):
                remaining=deadline-time.monotonic()
                if remaining<=0:raise TimeoutError('stage timed out '+action)
                return guest.wait_for(marker,remaining)
            if hold:wait('WAITING_FOR_GO');guest.go()
            reclaimed=None
            if action=='gc':
                while True:
                    serial=wait('GC complete=true reclaimed_chunks=')
                    match=re.search(r'GC complete=true reclaimed_chunks=(\d+)\r?\n',serial)
                    if match:
                        reclaimed=int(match.group(1))
                        if reclaimed<=0:raise RuntimeError('GC did not reclaim chunks')
                        break
                    time.sleep(.05)
            serial=wait(f'ACK action={action} value={value}')
            if 'BACKEND_VERIFIED backend=cxl cleanup=ReopenableCxlPmem' not in serial:
                raise RuntimeError('native CXL cleanup/backend not verified')
            if not re.search(r'NATIVE_MAP_SYNC_VERIFIED backend=cxl mappings=[1-9]\d*',serial):
                raise RuntimeError('actual native self-smaps MAP_SYNC verification absent')
            if f'NATIVE_LOG_VMA path={a.store_dir}/log ' not in serial:
                raise RuntimeError('actual mapping is not the fresh store log')
            if hold:guest.qmp('stop');guest.cut()
            else:
                wait('CXL_GUEST_PASS')
                if guest.proc.wait(timeout=max(.1,deadline-time.monotonic()))!=0:raise RuntimeError('read exit')
            state=control(root/'control.sock',{'operation':'status'})
            if state['result']['health']['dsc']!=1 or state['result']['health']['image_uuid']!=health['image_uuid']:
                raise RuntimeError('history/authority changed')
            for op in ['powercut','restart']:
                reply=control(root/'control.sock',{'operation':op,'execution_stopped':True,
                              **({'gpf':True} if op=='powercut' else {})})
                (root/(action+'-'+op+'.json')).write_text(json.dumps(reply,indent=2))
                if reply['result']['health']['dsc']!=1:raise RuntimeError('DSC history changed')
            report['actions'][action]={'passed':True,'ack':value,'actual_native_map_sync_verified':True,
                                      'health':state['result']['health'],'counters':state['result']['counters']}
            if reclaimed is not None:report['actions'][action]['reclaimed_chunks']=reclaimed
            print('MAP_SYNC_ACTION_PASS',action,value,flush=True)
        after=old_app_hashes(root/'durable',root/'old-after')
        report['old_app_after']=after
        if before!=after:raise RuntimeError('old P5 log/manifest content changed')
        report['old_app_unchanged']=True
        final=control(root/'control.sock',{'operation':'get_health'})['result']
        if final['dsc']!=1 or final['armed'] or final['image_uuid']!=health['image_uuid']:
            raise RuntimeError('final health identity/history not preserved')
        report['final_health']=final
        report['passed']=True;return 0
    except Exception as error:
        report['passed']=False;report['error']=str(error);return 1
    finally:
        if guest is not None and guest.proc.poll() is None:guest.cut()
        if service is not None and service.poll() is None:service.terminate();service.wait(timeout=15)
        (root/'report.json').write_text(json.dumps(report,indent=2));print(json.dumps(report,indent=2))


if __name__=='__main__':raise SystemExit(main())
