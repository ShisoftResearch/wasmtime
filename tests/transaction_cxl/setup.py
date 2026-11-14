#!/usr/bin/env python3
"""Build/run an isolated functional CXL guest; never validates persistence faults."""
import argparse
import gzip
import json
import os
from pathlib import Path
import re
import shutil
import sys
import time
import hashlib
import subprocess as sp

CACHE = Path('/home/shisoft/.cache/wasmtime-cxl-failures/guest')
HERE = Path(__file__).resolve().parent / 'guest'
KVER = '7.0.0-43-generic'
FORK_PIN = 'd986b2f591c00cbf4e676863ba8199523ceda3f0'
PACKAGES = ['linux-image-unsigned-'+KVER, 'cxl', 'ndctl', 'libndctl6',
            'libdaxctl1', 'libcxl1', 'libiniparser4']

def run(args, **kw):
    return sp.run([str(a) for a in args], check=True, **kw)

def build(fixture_bin=None):
    debs = CACHE/'debs'; debs.mkdir(parents=True, exist_ok=True)
    run(['apt-get', 'download', *PACKAGES], cwd=debs)
    root = CACHE/'root'; root.mkdir(exist_ok=True)
    for p in debs.glob('*.deb'):
        run(['dpkg-deb', '-x', p, root])
    provenance = {'packages': {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in debs.glob('*.deb')}, 'fork_pin': FORK_PIN}
    tree = Path('/home/shisoft/.cache/cxlmemsim-assessment-1gmyuh4p/tree.json')
    tree_data = json.loads(tree.read_text())
    provenance['cxlmemsim_tree'] = tree_data['sha']
    assert next(e['sha'] for e in tree_data['tree'] if e['path']=='lib/qemu') == FORK_PIN
    (CACHE/'provenance.json').write_text(json.dumps(provenance,indent=2))
    for d in ['bin','sbin','proc','sys','dev','run','mnt','lib64']:
        (root/d).mkdir(exist_ok=True)
    def copy(src, dst=None):
        dst = root / str(dst or src).lstrip('/')
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst, follow_symlinks=True)
    copy('/usr/bin/busybox','bin/busybox')
    copy('/usr/sbin/modprobe','sbin/modprobe')
    copy('/usr/sbin/mkfs.ext4','sbin/mkfs.ext4')
    if fixture_bin:
        run(['strip','-o',root/'fixture',Path(fixture_bin).resolve()])
        (root/'fixture').chmod(0o755)
        provenance['fixture_sha256'] = hashlib.sha256((root/'fixture').read_bytes()).hexdigest()
        (CACHE/'provenance.json').write_text(json.dumps(provenance,indent=2))
    # Resolve transitive dependencies against extracted distro libraries first.
    env = dict(os.environ, LD_LIBRARY_PATH=str(root/'usr/lib/x86_64-linux-gnu'))
    executables = [root/'usr/bin/cxl',root/'usr/bin/ndctl',root/'sbin/modprobe',root/'sbin/mkfs.ext4']
    if (root/'fixture').exists(): executables.append(root/'fixture')
    for exe in executables:
        out = sp.check_output(['ldd',str(exe)], env=env, text=True)
        if 'not found' in out: raise RuntimeError(out)
        for lib in re.findall(r'(?:=>\s+)?(/[^\s]+)',out):
            src = Path(lib)
            if not src.is_relative_to(root): copy(src)
    mods = root/'lib/modules'/KVER; mods.mkdir(parents=True,exist_ok=True)
    for name in ['modules.dep','modules.alias','modules.softdep','modules.builtin','modules.builtin.modinfo']:
        p = Path('/lib/modules')/KVER/name
        if p.exists(): copy(p)
    for module in ['cxl_acpi','cxl_pci','cxl_port','cxl_mem','cxl_pmem','nd_pmem']:
        out = sp.check_output(['modprobe','--show-depends','-S',KVER,module],text=True)
        for line in out.splitlines():
            if line.startswith('insmod '): copy(line.split()[1])
    copy(HERE/'init','init')
    run(['gcc','-static','-O2','-Wall','-Wextra','-o',root/'probe',HERE/'probe.c'])
    run(['gcc','-static','-O2','-Wall','-Wextra','-o',root/'word',HERE/'word.c'])
    listing = sp.check_output(['find','.','-print0'],cwd=root)
    archive = sp.check_output(['cpio','--null','-o','--format=newc','--quiet'],cwd=root,input=listing)
    with gzip.open(CACHE/'initramfs.cpio.gz','wb') as f: f.write(archive)
    for name,path in [('initramfs_sha256',CACHE/'initramfs.cpio.gz'),('fixture_sha256',root/'fixture')]:
        if path.exists():
            with path.open('rb') as stream: provenance[name]=hashlib.file_digest(stream,'sha256').hexdigest()
    (CACHE/'provenance.json').write_text(json.dumps(provenance,indent=2))

def cache_path(path):
    path = Path(path).resolve()
    if not path.is_relative_to(CACHE.resolve()):
        raise ValueError('guest outputs/backing files must remain inside '+str(CACHE))
    return path


class Guest:
    def __init__(self, proc, out, backing):
        self.proc, self.out, self.backing = proc, out, backing

    def wait_for(self, marker, timeout=180):
        deadline = time.monotonic()+timeout
        while time.monotonic() < deadline:
            serial = (self.out/'serial.log').read_text() if (self.out/'serial.log').exists() else ''
            if 'CXL_GUEST_FAIL' in serial:
                raise RuntimeError('guest failure: '+str(self.out/'serial.log'))
            if marker in serial: return serial
            if self.proc.poll() is not None:
                raise RuntimeError('guest exited before '+marker+': '+str(self.out))
            time.sleep(.1)
        raise TimeoutError(marker+': '+str(self.out))

    def go(self):
        import socket
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(5)
            sock.connect(str(self.out/'console.sock'))
            sock.sendall(b'GO\n')
            # Keep the console attached until the kernel consumes the line.
            time.sleep(.2)

    def cut(self):
        # SIGKILL never asks QEMU/guest to drain, close, or flush.
        if self.proc.poll() is None: self.proc.kill()
        return self.proc.wait(timeout=10)

    def qmp(self, command, arguments=None):
        sys.path.insert(0,str(HERE))
        from qmp import query
        reply = query(self.out/'qmp.sock',command,arguments or {})
        if 'error' in reply['response']: raise RuntimeError(reply)
        return reply


def start(args):
    CACHE.mkdir(parents=True,exist_ok=True)
    import tempfile
    if args.run_dir:
        out = cache_path(args.run_dir)
        out.mkdir()  # Never overwrite previous launch metadata or logs.
    else:
        out = Path(tempfile.mkdtemp(prefix='run-',dir=CACHE))
    reuse = bool(args.reuse_run_dir or args.pmem or args.lsa)
    if args.reuse_run_dir and (args.pmem or args.lsa): raise ValueError('choose a reuse source')
    if args.reuse_run_dir:
        source = cache_path(args.reuse_run_dir)
        backing = json.loads((source/'launch.json').read_text())['backing']
    elif args.pmem and args.lsa:
        backing = {'pmem':str(cache_path(args.pmem)), 'lsa':str(cache_path(args.lsa))}
    elif args.pmem or args.lsa:
        raise ValueError('--pmem and --lsa are required together')
    else:
        backing = {name:str(out/name) for name in ['pmem','lsa']}
    if args.mode in ['dirty','fenced','recover'] and not reuse:
        raise ValueError('existing-storage mode requires explicit backing source')
    if reuse and args.mode in ['smoke','prepare']:
        raise ValueError('refusing to format reused backing storage')
    if args.mode == 'prepare' and not args.fresh:
        raise ValueError('prepare requires --fresh and newly created backing')
    if args.fresh and args.mode != 'prepare': raise ValueError('--fresh is only valid for prepare')
    for name,size in [('pmem',512*1024**2),('lsa',2*1024**2)]:
        path=cache_path(backing[name])
        if reuse:
            if not path.is_file() or path.stat().st_size != size: raise ValueError('bad backing '+str(path))
        else:
            with path.open('xb') as f: f.truncate(size)
    kernel = ['console=ttyS0','rdinit=/init','panic=-1','cxl.mode='+args.mode]
    if args.fresh: kernel.append('cxl.fresh=1')
    if args.hold: kernel.append('cxl.hold=1')
    if args.value is not None: kernel.append('cxl.value='+args.value)
    if any(x.startswith('cxl.') for arg in args.kernel_arg for x in arg.split()):
        raise ValueError('use mode/fresh/hold/value options for cxl kernel arguments')
    if args.fixture_action: kernel.append('cxl.fixture='+args.fixture_action)
    if args.fixture_hold: kernel.append('cxl.fixture_hold=1')
    kernel += args.kernel_arg
    kernel_image=cache_path(args.kernel_image) if args.kernel_image else CACHE/'root/boot'/('vmlinuz-'+KVER)
    initrd=cache_path(args.initrd) if args.initrd else CACHE/'initramfs.cpio.gz'
    cmd = [args.qemu,'-machine','q35,cxl=on','-accel',
           'tcg,thread=single' if args.accel=='tcg' and args.vcpus==1 else args.accel,
           '-cpu','max,hypervisor=off' if args.accel=='tcg' else 'host,hypervisor=off',
           '-m','1G','-smp',str(args.vcpus),'-display','none',
           '-chardev',f'socket,id=console,path={out}/console.sock,server=on,wait=off,logfile={out}/serial.log',
           '-serial','chardev:console','-monitor','none','-no-reboot',
           '-kernel',str(kernel_image),
           '-initrd',str(initrd),'-append',' '.join(kernel),
           '-object',f"memory-backend-file,id=pmem,mem-path={backing['pmem']},size=512M,share=on",
           '-object',f"memory-backend-file,id=lsa,mem-path={backing['lsa']},size=2M,share=on",
           '-device','pxb-cxl,bus_nr=12,bus=pcie.0,id=cxl.1',
           '-device','cxl-rp,port=0,bus=cxl.1,id=root_port13,chassis=0,slot=2',
           '-device','cxl-type3,bus=root_port13,persistent-memdev=pmem,lsa=lsa,id=cxl-pmem0,sn=1',
           '-M','cxl-fmw.0.targets.0=cxl.1,cxl-fmw.0.size=1G',
           '-qmp',f'unix:{out}/qmp.sock,server=on,wait=off',*args.qemu_arg]
    metadata = {'command':cmd,'qemu_version':sp.check_output([args.qemu,'--version'],text=True),
                'backing':backing,'mode':args.mode,'fixture_action':args.fixture_action,'fork_pin':FORK_PIN,
                'scope':'functional unless independently validated against service durable shadow',
                'persistence_env':{k:v for k,v in os.environ.items() if k.startswith('CXL_')}}
    metadata['artifact_hashes']={}
    for name,path in [('kernel',kernel_image),('initrd',initrd)]:
        with path.open('rb') as stream: metadata['artifact_hashes'][name]=hashlib.file_digest(stream,'sha256').hexdigest()
    metadata['build_provenance']=json.loads((CACHE/'provenance.json').read_text())
    executable=Path(shutil.which(args.qemu) or args.qemu)
    with executable.open('rb') as stream: metadata['qemu_sha256']=hashlib.file_digest(stream,'sha256').hexdigest()
    (out/'launch.json').write_text(json.dumps(metadata,indent=2))
    with (out/'qemu.log').open('w') as log:
        proc = sp.Popen(cmd,stdout=log,stderr=sp.STDOUT,start_new_session=True)
    (out/'pid').write_text(str(proc.pid))
    print(out,flush=True)
    return Guest(proc,out,backing)


def launch(args):
    guest=start(args)
    if args.action=='start': return 0
    passed=False
    try:
        guest.wait_for('CXL_GUEST_PASS',args.timeout)
        if args.counter_command:
            reply=guest.qmp(args.counter_command,json.loads(args.counter_arguments))
            (guest.out/'counters.json').write_text(json.dumps(reply,indent=2))
        passed=guest.proc.wait(timeout=15)==0
    except (TimeoutError,RuntimeError,sp.TimeoutExpired,OSError) as error:
        (guest.out/'error.txt').write_text(str(error))
    finally:
        if guest.proc.poll() is None: guest.cut()
    (guest.out/'result.json').write_text(json.dumps({'passed':passed},indent=2))
    print('PASS' if passed else 'FAIL',guest.out/'serial.log',flush=True)
    return 0 if passed else 1


def parser():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('action',choices=['build','run','start'])
    p.add_argument('--qemu',default='qemu-system-x86_64')
    p.add_argument('--accel',choices=['tcg','kvm'],default='tcg')
    p.add_argument('--vcpus',type=int,choices=[1,2],default=1)
    p.add_argument('--mode',choices=['smoke','prepare','dirty','fenced','recover'],default='smoke')
    p.add_argument('--initrd',help='explicit cached immutable initramfs')
    p.add_argument('--kernel-image',help='explicit cached immutable kernel')
    p.add_argument('--fixture-bin',help='copy and strip compiled Wasmtime ignored test binary into initramfs')
    p.add_argument('--fixture-action',choices=['seed','update','read','gc'])
    p.add_argument('--fixture-hold',action='store_true')
    p.add_argument('--fresh',action='store_true')
    p.add_argument('--hold',action='store_true')
    p.add_argument('--value',help='uint64 workload value, or expected recovery value')
    p.add_argument('--run-dir')
    p.add_argument('--reuse-run-dir')
    p.add_argument('--pmem')
    p.add_argument('--lsa')
    p.add_argument('--kernel-arg',action='append',default=[])
    p.add_argument('--qemu-arg',action='append',default=[])
    p.add_argument('--counter-command')
    p.add_argument('--counter-arguments',default='{}')
    p.add_argument('--timeout',type=int,default=180)
    return p


if __name__ == '__main__':
    a=parser().parse_args()
    if a.action=='build': build(a.fixture_bin)
    else: raise SystemExit(launch(a))
