#!/usr/bin/env python3
"""Freeze exact pre-TRG5 guest artifacts and index positive/failed evidence separately."""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import shutil
import subprocess

CACHE=Path('/home/shisoft/.cache/wasmtime-cxl-failures/guest')
HERE=Path(__file__).resolve().parent


def digest(path):
    with Path(path).open('rb') as f: return hashlib.file_digest(f,'sha256').hexdigest()


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--output',default=str(CACHE/'frozen-pre-trg5'))
    a=p.parse_args(); out=Path(a.output).resolve()
    if not out.is_relative_to(CACHE): p.error('output must be in guest cache')
    out.mkdir()  # Never overwrite an earlier checkpoint.
    proof=CACHE/'fixture-cuts-vyi9u6zb'
    launch=json.loads((proof/'update/launch.json').read_text())
    artifacts={}
    files={'fixture':CACHE/'root/fixture','initramfs.cpio.gz':CACHE/'initramfs.cpio.gz',
           'vmlinuz':CACHE/'root/boot/vmlinuz-7.0.0-43-generic',
           'qemu-system-x86_64':Path(launch['command'][0])}
    expected={'fixture':launch['build_provenance']['fixture_sha256'],
              'initramfs.cpio.gz':launch['build_provenance']['initramfs_sha256'],
              'qemu-system-x86_64':launch['qemu_sha256']}
    for name,source in files.items():
        sha=digest(source)
        if name in expected and expected[name]!=sha: raise RuntimeError('artifact changed: '+name)
        shutil.copyfile(source,out/name)
        (out/name).chmod(0o555 if name in ['fixture','qemu-system-x86_64'] else 0o444)
        artifacts[name]={'sha256':sha,'bytes':source.stat().st_size,'original':str(source),'frozen':str(out/name)}
    shutil.copyfile(CACHE/'provenance.json',out/'guest-build-provenance.json')
    shutil.copyfile(CACHE.parent/'qemu/provenance.json',out/'qemu-build-provenance.json')
    source_dir=out/'guest-source';source_dir.mkdir()
    for src in [HERE.parent/'setup.py',*HERE.iterdir()]:
        if src.is_file(): shutil.copyfile(src,source_dir/src.name)
    positives={}
    for name,run in [('raw_fsdax',CACHE/'native-cuts-d3nndx8k'),('production_filebacked',proof)]:
        report=json.loads((run/'report.json').read_text())
        if report.get('passed') is not True: raise RuntimeError('not positive evidence '+str(run))
        shutil.copyfile(run/'report.json',out/(name+'-report.json'))
        positives[name]={'directory':str(run),'report_sha256':digest(run/'report.json'),'report':report}
    manifest={
        'frozen_at':datetime.datetime.now(datetime.timezone.utc).isoformat(),
        'checkpoint':'pre-TRG5 metadata publication fix; TRG4 fixture/baseline',
        'source_identity':{'base_commit':subprocess.check_output(['git','rev-parse','HEAD'],cwd=HERE,text=True).strip(),
            'exact_dirty_rust_source_snapshot_recorded':False,
            'limitation':'base commit is not the exact uncommitted Rust source; frozen ELF and initrd identify the executed artifacts',
            'worker_confirmation':'Rust worker confirmed TRG5 edits began after this fixture packaging'},
        'rust_profile':{'command':'CARGO_TARGET_DIR=/home/shisoft/Dropbox/Code/Research/wasmtime/target cargo test -p wasmtime --lib --features transaction,transaction-address-offset cxl_native_guest_fixture -- --ignored --nocapture',
            'backend':'checked FileBacked production storage on Linux ext4 fsdax',
            'not_qualified':['Rust native CLWB backend','subsequent TRG5 metadata fix','initial provisioning persistence','GC cut','torn commit schedule'],
            'binary_build_id':'aa921db88b4962cc8f3b703138879467753aec60','seed_log_blocks':256},
        'execution_profile':{'qemu_fork_pin':launch['fork_pin'],'vcpus':1,'acceleration':'tcg,thread=single',
            'kernel':'7.0.0-43-generic','namespace':'fsdax,map=mem','service_capacity':536870912,
            'env':launch['persistence_env'],'transport':'TCP native op0 read, op1 store, op14 writeback, op5 fence',
            'qemu_firmware_path':'/home/shisoft/.cache/wasmtime-cxl-failures/qemu/qemu-cxl-type2-d986b2f591c00cbf4e676863ba8199523ceda3f0/pc-bios'},
        'artifacts':artifacts,'positive_evidence':positives,
        'guest_source_sha256':{p.name:digest(p) for p in source_dir.iterdir() if p.is_file()},
        'baseline':{'filesystem':str(CACHE/'run-kg892ofj'),'application':str(CACHE/'fixture-bootstrap-bdbo3hgv/seed'),
            'qualification':'clean stock guest filesystem and seed41 imported as preexisting durable baseline; strict update ACK42/cold-read42 qualified'},
        'excluded_attempts':{
            'native-cuts-rzu5nw0n':'map=dev metadata RPC flood; explicitly stopped before proof',
            'native-cuts-8d3cjc_b':'ENOSPC interrupted recovery',
            'fixture-cuts-v2vmwnol':'native initial provisioning stopped before seed ACK due volume',
            'fixture-cuts-36eg_f2x':'overstrict preflight wrongly required absent optional memory file; no runtime persistence result',
            'cuts-44uu4yxu':'stock-only controller test, not persistence proof'}}
    (out/'manifest.json').write_text(json.dumps(manifest,indent=2))
    print(out/'manifest.json')


if __name__=='__main__': main()
