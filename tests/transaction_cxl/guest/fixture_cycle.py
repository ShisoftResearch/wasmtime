#!/usr/bin/env python3
"""Cold-recover the production Wasmtime fixture through strict fsdax/service cuts."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time
sys.dont_write_bytecode=True
from native_cycle import setup, control


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--baseline',help='legacy FileBacked baseline; native CXL provisions fresh storage')
    p.add_argument('--initialize-cxl-health',action='store_true',help='CXL only: import clean no-application filesystem before native Create; never recovery')
    p.add_argument('--failed-gpf-check',action='store_true',help='after passing native update/read, require sticky DSC failure to reject another Open')
    p.add_argument('--backend',choices=['cxl','optane','file'],default='cxl')
    p.add_argument('--output-root',help='existing/new output parent inside guest cache')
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
    if a.backend == 'optane':
        p.error('this CXL simulator runner does not qualify or write Optane hardware')
    if a.backend == 'cxl':
        if not a.initialize_cxl_health or a.baseline or a.application_baseline or a.durable_image or a.gc_only:
            p.error('native CXL provisions fresh storage with --initialize-cxl-health; no baseline/image/health import is allowed')
    elif a.initialize_cxl_health or a.failed_gpf_check:
        p.error('CXL health options require --backend cxl')
    baseline=setup.cache_path(a.baseline) if a.baseline else None
    meta=None
    baseline_serial=''
    if a.backend=='file':
        if baseline is None: p.error('FileBacked requires --baseline')
        meta=json.loads((baseline/'launch.json').read_text())
        baseline_serial=(baseline/'serial.log').read_text()
        if a.application_baseline:
            required_ack='ACK action=read value=42' if a.gc_only else 'ACK action=seed value=41'
            if required_ack not in baseline_serial or 'CXL_GUEST_PASS' not in baseline_serial:
                p.error('application baseline requires acknowledged clean seed')
            if a.through=='seed': p.error('seed is already bootstrapped')
        elif meta['mode']!='prepare' or 'BASELINE_ACK_STABLE' not in baseline_serial:
            p.error('requires clean prepare baseline')
    def require_backend(serial):
        if a.backend == 'file':
            if 'BACKEND_VERIFIED backend=file cleanup=FileBacked' not in serial and 'backend=file-backed' not in serial:
                raise RuntimeError('explicit file fixture backend evidence missing')
        else:
            cleanup='ReopenableCxlPmem' if a.backend=='cxl' else 'ReopenableDaxPmem'
            if f'BACKEND_VERIFIED backend={a.backend} cleanup={cleanup}' not in serial:
                raise RuntimeError('native backend/cleanup assertion missing; refusing fallback')
    if a.application_baseline:
        require_backend(baseline_serial)
    output=setup.cache_path(a.output_root) if a.output_root else setup.CACHE
    output.mkdir(parents=True,exist_ok=True)
    root=Path(tempfile.mkdtemp(prefix='c-' if a.output_root else 'fixture-cuts-',dir=output)); print(root,flush=True)
    report={'scope':'actual Wasmtime public native PMEM backend on strict simulator' if a.backend!='file' else 'checked FileBacked on strict CXL fsdax',
            'backend':a.backend,'initial_provisioning_durability_qualified':False,
            'health_contract':'strict DSC and namespace/device identity bound by native manifest; protected CXL buffer/media profile' if a.backend=='cxl' else 'legacy generic shadow',
            'baseline':str(baseline) if baseline else 'fresh strict CXL filesystem under same health authority','application_seed_stock_imported':a.application_baseline,'recovery_mount':'rw,dax=always; journal/log repair permitted','actions':{}}
    service=None; guest=None
    try:
        backing=None
        if a.backend=='file':
            source=dict(meta['backing'])
            if a.durable_image:
                image=setup.cache_path(a.durable_image)
                source={'pmem':str(image),'lsa':str(image.with_suffix('.lsa'))}
            for src,dst in [('pmem','pmem'),('lsa','lsa'),('pmem','durable'),('lsa','durable.lsa')]:
                subprocess.run(['cp','--sparse=always',source[src],str(root/dst)],check=True)
            backing={'pmem':str(root/'pmem'),'lsa':str(root/'lsa')}
        env=dict(os.environ,PYTHONPATH=str(setup.HERE.parent))
        server=[sys.executable,'-m','sim.server','--image',str(root/'durable'),
                '--capacity','536870912','--control',str(root/'control.sock'),
                '--trace',str(root/'events.jsonl'),'--port','0']
        if a.backend=='cxl': server+=['--profile','cxl','--initialize-cxl-health']
        report['service_command']=server
        with (root/'service.log').open('w') as log:
            service=subprocess.Popen(server,env=env,stdout=log,stderr=subprocess.STDOUT)
        deadline=time.monotonic()+30
        while not (root/'service.log').read_text().strip():
            if service.poll() is not None or time.monotonic()>deadline: raise RuntimeError('service start')
            time.sleep(.1)
        announcement=json.loads((root/'service.log').read_text().splitlines()[0])
        port=announcement['port']
        if a.backend=='cxl':
            if announcement.get('profile')!='cxl' or announcement.get('health',{}).get('dsc')!=0:
                raise RuntimeError('clean native CXL health initialization not confirmed')
            report['initial_health']=announcement['health']
            os.environ['CXL_PERSIST_PROFILE']='cxl'
        os.environ.update(CXL_PERSIST_STRICT='1',CXL_TRANSPORT_MODE='tcp',CXL_MEMSIM_HOST='127.0.0.1',CXL_MEMSIM_PORT=str(port))
        def boot(action,folder,hold):
            argv=['start','--qemu',a.qemu,'--mode','fenced' if hold else 'recover',
                  '--fixture-action',action,'--vcpus','1','--pmem',backing['pmem'],
                  '--lsa',backing['lsa'],'--run-dir',str(root/folder)]
            for extra in a.qemu_arg: argv+=['--qemu-arg='+extra]
            if a.initrd: argv+=['--initrd',a.initrd]
            if a.kernel_image: argv+=['--kernel-image',a.kernel_image]
            if hold: argv+=['--hold','--fixture-hold']
            # setup.py intentionally rejects reserved CXL --kernel-arg values.
            # Its raw QEMU argument escape hatch selects one complete final cmdline.
            kernel=['console=ttyS0','rdinit=/init','panic=-1',
                    'cxl.mode='+('fenced' if hold else 'recover'),'cxl.fixture='+action,
                    'cxl.backend='+a.backend]
            if hold: kernel+=['cxl.hold=1','cxl.fixture_hold=1']
            argv+=['--qemu-arg=-append','--qemu-arg='+' '.join(kernel)]
            guest=setup.start(setup.parser().parse_args(argv))
            deadline=time.monotonic()+a.timeout
            wait=guest.wait_for
            def bounded_wait(marker,timeout=a.timeout):
                remaining=deadline-time.monotonic()
                if remaining<=0: raise TimeoutError('guest stage exceeded hard timeout: '+str(guest.out))
                return wait(marker,min(timeout,remaining))
            guest.wait_for=bounded_wait
            return guest
        if a.backend=='cxl':
            # No preexisting labels: namespace, filesystem and application share one
            # real health UUID-derived serial from initial provisioning onward.
            argv=['start','--qemu',a.qemu,'--mode','prepare','--fresh','--vcpus','1',
                  '--run-dir',str(root/'fs')]
            for extra in a.qemu_arg: argv+=['--qemu-arg='+extra]
            if a.initrd: argv+=['--initrd',a.initrd]
            if a.kernel_image: argv+=['--kernel-image',a.kernel_image]
            argv+=['--qemu-arg=-append','--qemu-arg=console=ttyS0 rdinit=/init panic=-1 cxl.mode=prepare cxl.fresh=1 cxl.backend=cxl']
            guest=setup.start(setup.parser().parse_args(argv))
            guest.wait_for('CXL_GUEST_PASS',a.timeout)
            if guest.proc.wait(timeout=a.timeout)!=0: raise RuntimeError('initial CXL filesystem prepare failed')
            if 'BASELINE_ACK_STABLE' not in (guest.out/'serial.log').read_text():
                raise RuntimeError('CXL filesystem prepare lacked word baseline')
            backing=guest.backing
            status=control(root/'control.sock',{'operation':'status'})
            if status['result']['health']['dsc']!=0 or status['result']['health']['failed'] or status['result']['health']['armed']:
                raise RuntimeError('filesystem prepare lacks completed normal GPF/clean DSC0')
            with (root/'durable').open('rb') as image:
                image.seek(4096); pfn_signature=image.read(16)
            report['filesystem_prepare']={'run':str(guest.out),'health':status['result']['health'],
                                          'crash_durability_qualified':False,
                                          'media_pfn_signature_dpa':4096,
                                          'media_pfn_signature_hex':pfn_signature.hex()}
            if pfn_signature!=b'NVDIMM_PFN_INFO\0':
                raise RuntimeError('normal GPF media lacks PFN superblock at DPA4096; do not seed from visible-only data')
            boundaries={}
            for op in ['powercut','restart']:
                reply=control(root/'control.sock',{'operation':op,'execution_stopped':True,
                    **({'gpf':True} if op=='powercut' else {})})
                (root/('fs-normal-exit-'+op+'.json')).write_text(json.dumps(reply,indent=2))
                boundaries[op]=reply['result']
            report['filesystem_prepare']['normal_exit_cache_discard']={
                'classification':'validation reboot after completed normal GPF; not an injected application fault',
                'boundaries':boundaries}
            print('FILESYSTEM_PREPARED_MEDIA_VERIFIED_AND_CACHE_DISCARDED',guest.out,flush=True)
        for action in (['gc'] if a.gc_only else ['update','gc'] if a.application_baseline else ['seed','update','gc']):
            guest=boot(action,action,True)
            guest.wait_for('WAITING_FOR_GO',a.timeout)
            status=control(root/'control.sock',{'operation':'status'})
            (root/(action+'-armed.json')).write_text(json.dumps(status,indent=2))
            guest.go()
            value=41 if action=='seed' else 42
            gc_reclaimed=None
            if action=='gc':
                # Require a complete non-noop GC result before accepting its ACK.
                while True:
                    gc_serial=guest.wait_for('GC complete=true reclaimed_chunks=',a.timeout)
                    gc=re.search(r'GC complete=true reclaimed_chunks=(\d+)\r?\n',gc_serial)
                    if gc is not None:
                        gc_reclaimed=int(gc.group(1))
                        if gc_reclaimed<=0:
                            raise RuntimeError('native GC reclaimed zero chunks; retirement is not qualified')
                        break
                    time.sleep(.05)
            workload_serial=guest.wait_for(f'ACK action={action} value={value}',a.timeout)
            require_backend(workload_serial)
            guest.qmp('stop')
            status=control(root/'control.sock',{'operation':'status'})
            counters=status['result']['counters']
            if not all(counters.get(key,0)>0 for key in ['store','writeback','fence','protected-unit' if a.backend=='cxl' else 'persist-unit']):
                raise RuntimeError('native service activity absent; refusing stock-file fallback claim')
            (root/(action+'-before-cut.json')).write_text(json.dumps(status,indent=2))
            guest.cut()
            if a.backend=='cxl' and (status['result'].get('health',{}).get('dsc')!=0 or status['result'].get('health',{}).get('failed') is not False):
                raise RuntimeError('unexpected native health degradation before normal GPF')
            for op in ['powercut','restart']:
                reply=control(root/'control.sock',{'operation':op,'execution_stopped':True,**({'gpf':True} if op=='powercut' and a.backend=='cxl' else {})})
                (root/(action+'-'+op+'.json')).write_text(json.dumps(reply,indent=2))
            with (root/'durable').open('rb') as image:
                digest=hashlib.file_digest(image,'sha256').hexdigest()
            guest=boot('read',action+'-recover',False)
            recovery_serial=guest.wait_for(f'ACK action=read value={value}',a.timeout)
            require_backend(recovery_serial)
            guest.wait_for('CXL_GUEST_PASS',a.timeout)
            if guest.proc.wait(timeout=a.timeout)!=0: raise RuntimeError('fixture recover exit')
            final_status=control(root/'control.sock',{'operation':'status'})
            if a.backend=='cxl' and (final_status['result']['health']['dsc']!=0 or final_status['result']['health']['failed'] or final_status['result']['health']['armed']):
                raise RuntimeError('recovery exit lacks completed normal GPF/clean DSC0')
            (root/(action+'-after-recovery.json')).write_text(json.dumps(final_status,indent=2))
            report['actions'][action]={'ack':value,'cold_recovered':value,'passed':True,
                'backend':a.backend,'backend_cleanup_verified':True,
                'health_before_cut':status['result'].get('health'),'health_after_recovery':final_status['result'].get('health'),
                'before_cut_counters':status['result']['counters'],'after_recovery_counters':final_status['result']['counters'],
                'durable_sha256_after_cut':digest}
            if action=='gc':
                report['actions'][action]['reclaimed_chunks']=gc_reclaimed
                report['actions'][action]['retirement_qualified']=True
            if a.backend=='cxl':
                # A process exit is not a device-visible CPU-cache discard in the
                # service. Explicitly reset it before admitting another guest.
                boundaries={}
                for op in ['powercut','restart']:
                    reply=control(root/'control.sock',{'operation':op,'execution_stopped':True,
                        **({'gpf':True} if op=='powercut' else {})})
                    (root/(action+'-normal-exit-'+op+'.json')).write_text(json.dumps(reply,indent=2))
                    boundaries[op]=reply['result']
                report['actions'][action]['normal_exit_cache_discard']={
                    'classification':'validation reboot after completed normal GPF; not another ACK-boundary cut',
                    'boundaries':boundaries}
            print('RECOVERED',action,value,flush=True)
            if action==a.through: break
        if a.failed_gpf_check:
            # Arm a live native writer, then discard every CPU before failed GPF.
            guest=boot('update','failed-workload',True)
            guest.wait_for('WAITING_FOR_GO',a.timeout)
            guest.go()
            require_backend(guest.wait_for('ACK action=update value=42',a.timeout))
            guest.qmp('stop'); guest.cut()
            prefailed=control(root/'control.sock',{'operation':'status'})
            (root/'failed-gpf-before-cut.json').write_text(json.dumps(prefailed,indent=2))
            if prefailed['result']['health'].get('dsc')!=0:
                raise RuntimeError('failed-GPF case did not start from healthy DSC0')
            failed=control(root/'control.sock',{'operation':'powercut','execution_stopped':True,'gpf':False,'units':0})
            (root/'failed-gpf-cut.json').write_text(json.dumps(failed,indent=2))
            health=failed['result']['health']
            if health.get('dsc')!=1 or health.get('failed') is not True:
                raise RuntimeError('failed GPF did not persist sticky DSC1')
            control(root/'control.sock',{'operation':'restart','execution_stopped':True})
            guest=boot('read','failed-recover',False)
            guest.proc.wait(timeout=a.timeout)
            serial=(guest.out/'serial.log').read_text()
            error_part=serial.split('running 1 test',1)[-1].split('CXL_GUEST_FAIL:',1)[0]
            if ('running 1 test' not in serial or 'CXL_GUEST_FAIL: fixture' not in serial
                    or 'ACK action=read' in serial or 'BACKEND_VERIFIED backend=cxl' in serial
                    or not re.search(r'(dirty.shutdown|DSC|shutdown counter)',error_part,re.IGNORECASE)):
                raise RuntimeError('failed-GPF native Open rejection not established: '+str(guest.out))
            final=control(root/'control.sock',{'operation':'get_health'})
            if final['result'].get('dsc')!=1 or final['result'].get('failed') is not True:
                raise RuntimeError('later clean shutdown cleared failed GPF evidence')
            report['failed_gpf']={'passed':True,'native_open_rejected':True,'ack_absent':True,
                                  'health_after_cut':health,'health_after_rejection':final['result'],
                                  'serial':str(guest.out/'serial.log')}
        report['passed']=True; return 0
    except Exception as error:
        report['passed']=False; report['error']=str(error); return 1
    finally:
        if guest is not None and guest.proc.poll() is None: guest.cut()
        if service is not None and service.poll() is None: service.terminate(); service.wait(timeout=15)
        (root/'report.json').write_text(json.dumps(report,indent=2)); print(json.dumps(report,indent=2))


if __name__=='__main__': raise SystemExit(main())
