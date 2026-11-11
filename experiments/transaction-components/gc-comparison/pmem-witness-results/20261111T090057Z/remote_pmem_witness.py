#!/usr/bin/env python3
"""Separate instruction-execution receipt for an already-built native PMem test.

No compiler, host package installer, GC benchmark, namespace formatter, or
baseline metadata writer is invoked. Only this task's fresh children are writable.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import time

TEST = 'runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path'
DOCKERFILE = '''FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends gdb numactl python3 binutils ca-certificates && rm -rf /var/lib/apt/lists/*
'''
# A software breakpoint is only a stop witness. Disable it and single-step the
# actual instruction before counting execution. One execution per static site
# is sufficient; these counters are lower bounds, never flush/timing metrics.
GDB_PYTHON = r'''
import gdb, hashlib, json, os, pathlib, re, struct, traceback
out = pathlib.Path('/witness-run/execution.json')
receipt = {'executed_sites': [], 'unexpected_stop': None}
try:
    config = json.loads(pathlib.Path('/witness-input/gdb-input.json').read_text())
    binary = pathlib.Path(config['binary'])
    receipt['binary_sha256'] = hashlib.sha256(binary.read_bytes()).hexdigest()
    assert receipt['binary_sha256'] == config['binary_sha256']
    receipt['pid_namespace'] = os.readlink('/proc/self/ns/pid')
    receipt['debugger_pid'] = os.getpid()
    receipt['debugger_status'] = pathlib.Path('/proc/self/status').read_text()
    receipt['numa_status'] = {k: re.search(r'^'+k+r':\s*(.*)$', receipt['debugger_status'], re.M).group(1)
                            for k in ('Cpus_allowed_list', 'Mems_allowed_list', 'CapEff', 'NoNewPrivs')}
    assert receipt['numa_status']['Cpus_allowed_list'] == '0-7'
    assert receipt['numa_status']['Mems_allowed_list'] == '0'
    gdb.execute('set pagination off')
    gdb.execute('set confirm off')
    gdb.execute('set disable-randomization off')
    gdb.execute('set debuginfod enabled off')
    gdb.execute('set print thread-events off')
    gdb.execute('starti')
    gdb.execute('set scheduler-locking step')
    inferior = gdb.selected_inferior()
    receipt['inferior_pid'] = inferior.pid
    receipt['inferior_status'] = pathlib.Path('/proc/%d/status' % inferior.pid).read_text()
    maps = pathlib.Path('/proc/%d/maps' % inferior.pid).read_text()
    receipt['initial_inferior_maps'] = maps
    elf = binary.read_bytes()[:64]
    assert elf[:4] == b'\x7fELF' and elf[4:6] == b'\x02\x01'
    elf_type = struct.unpack_from('<H', elf, 16)[0]
    if elf_type == 3:
        mappings = [line.split() for line in maps.splitlines()
                    if len(line.split()) >= 6 and line.split()[-1] == str(binary)
                    and int(line.split()[2], 16) == 0]
        assert len(mappings) == 1, mappings
        bias = int(mappings[0][0].split('-')[0], 16)
    else:
        assert elf_type == 2, elf_type
        bias = 0
    receipt['elf_type'] = elf_type
    receipt['load_bias'] = hex(bias)
    points = {}
    for site in config['sites']:
        match = re.match(r'([0-9a-fA-F]+):\s+(clwb|sfence)\b', site['instruction'])
        if not match:
            continue
        address = bias + int(match[1], 16)
        assert address not in points
        bp = gdb.Breakpoint('*0x%x' % address, internal=True)
        points[address] = (bp, site, match[2])
    assert points
    while inferior.pid:
        gdb.execute('continue')
        if not inferior.pid:
            break
        pc = int(gdb.parse_and_eval('$pc'))
        assert pc in points, 'unexpected stop at 0x%x' % pc
        bp, site, expected = points[pc]
        thread = gdb.selected_thread().global_num
        bp.enabled = False
        instruction = gdb.selected_frame().architecture().disassemble(pc, count=1)[0]
        assert re.match(r'^'+expected+r'\b', instruction['asm']), instruction
        length = instruction['length']
        before = bytes(inferior.read_memory(pc, length)).hex()
        gdb.execute('stepi')
        after = int(gdb.parse_and_eval('$pc'))
        assert gdb.selected_thread().global_num == thread
        assert after == pc + length, (hex(pc), hex(after), length)
        hit = dict(site, runtime_address=hex(pc), pc_after=hex(after),
                   opcode=expected, instruction_bytes=before,
                   decoded_instruction=instruction['asm'], thread=thread,
                   executions_witnessed=1, single_step_completed=True)
        receipt['executed_sites'].append(hit)
        print('PMEM_ACTUAL_INSTRUCTION_EXECUTED '+json.dumps(hit), flush=True)
    receipt['inferior_exit_code'] = int(gdb.parse_and_eval('$_exitcode'))
    counts = {op: sum(s['executions_witnessed'] for s in receipt['executed_sites'] if s['opcode'] == op)
              for op in ('clwb', 'sfence')}
    receipt['site_execution_lower_bounds'] = counts
    assert receipt['inferior_exit_code'] == 0, receipt['inferior_exit_code']
    assert counts['clwb'] > 0 and counts['sfence'] > 0, counts
    assert any(s['opcode'] == 'clwb' and 'DaxPmemMapping' in s['symbol'] for s in receipt['executed_sites'])
    receipt['successful'] = True
    out.write_text(json.dumps(receipt, indent=2)+'\n')
    print('PMEM_INFERIOR_EXIT=0', flush=True)
    print('PMEM_ACTUAL_SITE_EXECUTION clwb=%d sfence=%d' % (counts['clwb'], counts['sfence']), flush=True)
except BaseException as error:
    receipt['successful'] = False
    receipt['error'] = repr(error)
    receipt['traceback'] = traceback.format_exc()
    out.write_text(json.dumps(receipt, indent=2)+'\n')
    print(receipt['traceback'], flush=True)
    gdb.execute('quit 1')
'''


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def write_json(path, value):
    Path(path).write_text(json.dumps(value, indent=2) + '\n')


def logged(args, output, **kwargs):
    """No shell interpretation of commands, paths, or evidence contents."""
    p = subprocess.run(args, capture_output=True, text=True, **kwargs)
    Path(str(output) + '.stdout').write_text(p.stdout)
    Path(str(output) + '.stderr').write_text(p.stderr)
    write_json(str(output) + '.command.json', {'command': args, 'exit_code': p.returncode})
    return p


def verify_inputs(work, metadata, baseline_metadata, baseline_sites):
    assert digest(work / 'pmem-results/metadata.json') == digest(baseline_metadata), 'baseline metadata changed'
    assert digest(work / 'pmem-results/instruction-sites.json') == digest(baseline_sites), 'baseline sites changed'
    binary = Path(metadata['binary'])
    assert binary.is_file() and binary.is_relative_to(work / 'target'), binary
    assert digest(binary) == metadata['binary_sha256'], 'binary changed'
    source = work / 'src'
    hashes = {name: digest(source / name) for name in metadata['source_sha256']}
    assert hashes == metadata['source_sha256'], 'source changed'
    assert digest(source / 'Cargo.toml') == metadata['root_manifest_sha256']
    assert digest(source / 'Cargo.lock') == metadata['root_lock_sha256']
    return {'binary_sha256': digest(binary), 'source_sha256': hashes,
            'root_manifest_sha256': digest(source / 'Cargo.toml'),
            'root_lock_sha256': digest(source / 'Cargo.lock'),
            'original_metadata_sha256': digest(work / 'pmem-results/metadata.json'),
            'original_sites_sha256': digest(work / 'pmem-results/instruction-sites.json')}


def remote_main(args):
    work = Path(args.remote_work).expanduser().resolve()
    result = Path(args.remote_run).expanduser().resolve()
    assert result.is_relative_to(work / 'pmem-witness-results') and result.is_dir()
    metadata_path, sites_path = result / 'baseline-metadata.json', result / 'baseline-instruction-sites.json'
    metadata = json.loads(metadata_path.read_text())
    sites = json.loads(sites_path.read_text())
    before = verify_inputs(work, metadata, metadata_path, sites_path)
    write_json(result / 'verified-before.json', before)
    assert metadata['debugger_execution_witness'] is False, 'use a separate baseline input set for a later source'
    assert os.getuid() != 0, 'run as the authorized shisoft user'
    assert subprocess.check_output(['id', '-un'], text=True).strip() == 'shisoft'
    own_base = Path('/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft')
    assert own_base.is_dir() and own_base.stat().st_uid == os.getuid()
    mount = subprocess.check_output(['findmnt', '-T', str(own_base), '-J', '-o', 'TARGET,SOURCE,FSTYPE,OPTIONS,UUID'], text=True)
    write_json(result / 'mount.json', json.loads(mount))
    fs = json.loads(mount)['filesystems'][0]
    assert fs['fstype'] == 'xfs' and 'dax=always' in fs['options']
    ps = subprocess.check_output(['ps', '-u', str(os.getuid()), '-o', 'pid=,args='], text=True)
    # An independent sidecar never overlaps a GC timing executable.
    assert not any(re.search(r'/gc-comparison(?:\s|$)', line) for line in ps.splitlines()), 'GC timing active'
    (result / 'preflight-processes.txt').write_text(ps)
    (result / 'host-pid-namespace.txt').write_text(os.readlink('/proc/self/ns/pid')+'\n')
    build = result / 'image-build'
    build.mkdir()
    (build / 'Dockerfile').write_text(DOCKERFILE)
    image = 'wasmtime-pmem-witness-debugger:' + digest(build / 'Dockerfile')[:16]
    p = logged(['docker', 'build', '--pull', '--tag', image, str(build)], result / 'image-build', timeout=900)
    assert p.returncode == 0, p.stderr[-4000:]
    inspect = json.loads(subprocess.check_output(['docker', 'image', 'inspect', image], text=True))[0]
    write_json(result / 'image.json', {k: inspect[k] for k in ('Id', 'RepoTags', 'Created', 'Architecture', 'Os')})
    p = logged(['docker', 'run', '--rm', '--network', 'none', '--read-only', image,
                'sh', '-c', 'gdb --version && numactl --version && dpkg-query -W gdb numactl python3'], result / 'debugger-versions', timeout=60)
    assert p.returncode == 0, p.stderr
    inputs = result / 'container-inputs'
    inputs.mkdir()
    write_json(inputs / 'gdb-input.json', {'binary': metadata['binary'], 'binary_sha256': metadata['binary_sha256'], 'sites': sites})
    gdb_script = 'python\n' + GDB_PYTHON + '\nend\n'
    (inputs / 'witness.gdb').write_text(gdb_script)
    runs = []
    for capability in (False, True):
        pmem = Path(tempfile.mkdtemp(prefix='pmem-gdb-witness-', dir=own_base))
        (pmem / 'pmem0').mkdir(mode=0o700)
        (pmem / 'tmp').mkdir(mode=0o700)
        name = 'pmem-witness-' + result.name + ('-ptrace' if capability else '-plain')
        cmd = ['docker', 'create', '--name', name, '--network', 'none', '--ipc', 'private',
               '--read-only', '--user', f'{os.getuid()}:{os.getgid()}', '--cap-drop', 'ALL',
               '--security-opt', 'no-new-privileges', '--cpuset-cpus', '0-7', '--cpuset-mems', '0',
               '--pids-limit', '128', '--ulimit', 'core=0', '--tmpfs', '/tmp:rw,nosuid,nodev,size=128m',
               '--mount', f'type=bind,source={work / "src"},target={work / "src"},readonly',
               '--mount', f'type=bind,source={work / "target"},target={work / "target"},readonly',
               '--mount', f'type=bind,source={inputs},target=/witness-input,readonly',
               '--mount', f'type=bind,source={pmem},target=/witness-run',
               '--env', 'HOME=/tmp', '--env', 'LC_ALL=C.UTF-8', '--env', 'WASMTIME_TEST_REAL_PMEM=1',
               '--env', 'WASMTIME_TEST_DAX_PMEM_DIR=/witness-run/pmem0', '--env', 'TMPDIR=/witness-run/tmp']
        if capability:
            cmd += ['--cap-add', 'SYS_PTRACE']
        cmd += [image, 'numactl', '--physcpubind=0-7', 'gdb', '-nx', '--batch', '-x', '/witness-input/witness.gdb',
                '--args', metadata['binary'], '--exact', TEST, '--ignored', '--nocapture', '--test-threads=1']
        label = 'sys-ptrace' if capability else 'no-capabilities'
        p = logged(cmd, result / (label + '-create'), timeout=60)
        assert p.returncode == 0, p.stderr
        try:
            container = json.loads(subprocess.check_output(['docker', 'inspect', name], text=True))[0]
            write_json(result / (label + '-container.json'), {k: container[k] for k in ('Id', 'Name', 'Config', 'HostConfig', 'Mounts')})
            assert container['HostConfig']['PidMode'] not in ('host',) and not container['HostConfig']['PidMode'].startswith('container:')
            assert container['HostConfig']['NetworkMode'] == 'none'
            assert container['HostConfig']['Privileged'] is False
            assert container['HostConfig']['ReadonlyRootfs'] is True
            started = time.time()
            p = logged(['docker', 'start', '--attach', name], result / label, timeout=300)
            state = json.loads(subprocess.check_output(['docker', 'inspect', name], text=True))[0]['State']
            write_json(result / (label + '-state.json'), state)
            execution = json.loads((pmem / 'execution.json').read_text()) if (pmem / 'execution.json').exists() else None
            write_json(result / (label + '-execution.json'), execution)
            text = p.stdout + p.stderr
            success = bool(p.returncode == 0 and state['ExitCode'] == 0 and execution and execution['successful']
                           and execution['inferior_exit_code'] == 0
                           and re.search(r'test result: ok\. 1 passed; 0 failed;', text)
                           and 'running 1 test' in text and TEST in text
                           and 'mode=RequireDaxPmem flush_kind=X86Clwb' in text
                           and 'reopened_exact_bytes=true' in text)
            row = {'cap_sys_ptrace_added': capability, 'container_command': cmd, 'exit_code': p.returncode,
                   'container_exit_code': state['ExitCode'], 'successful': success, 'pmem_child': str(pmem),
                   'started_utc': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(started)),
                   'completed_utc': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())}
            runs.append(row)
            assert execution is None or execution['pid_namespace'] != os.readlink('/proc/self/ns/pid')
            if success:
                final = {'schema': 'wasmtime-pmem-instruction-witness-v1', 'successful': True,
                         'scope': 'baseline binary only; instruction execution and reopen, not power-cut durability or GC timing',
                         'exact_test': TEST, 'baseline_metadata_debugger_execution_witness': metadata['debugger_execution_witness'],
                         'inputs': before, 'image_id': inspect['Id'], 'attempts': runs, 'execution': execution,
                         'mount': json.loads(mount), 'script_sha256': digest(__file__)}
                final['verified_after'] = verify_inputs(work, metadata, metadata_path, sites_path)
                assert final['inputs'] == final['verified_after']
                write_json(result / 'receipt.json', final)
                print('PMEM_WITNESS_SUCCESS '+json.dumps(execution['site_execution_lower_bounds']), flush=True)
                return
            # A sole capability retry is allowed only for an actual ptrace denial.
            denied = re.search(r'ptrace.*(?:not permitted|denied)|Could not trace|Could not trace the inferior', text, re.I)
            if capability or not denied:
                raise RuntimeError(text[-6000:])
        finally:
            subprocess.run(['docker', 'rm', '--force', name], check=True, capture_output=True, text=True)
            write_json(result / (label + '-pmem-leftovers.json'), [str(p.relative_to(pmem)) for p in pmem.rglob('*') if p.is_file()])
    raise RuntimeError('no instruction witness')


def local_main(args):
    baseline = Path(args.baseline_dir).resolve()
    output = Path(args.results_dir).resolve()
    assert output.name == 'pmem-witness-results'
    output.mkdir(exist_ok=True)
    run_id = time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())
    result = output / run_id
    result.mkdir()
    metadata = baseline / 'metadata.json'
    sites = baseline / 'instruction-sites.json'
    original = {str(p): digest(p) for p in (metadata, sites)}
    for src, dst in ((metadata, 'baseline-metadata.json'), (sites, 'baseline-instruction-sites.json')):
        (result / dst).write_bytes(src.read_bytes())
    assert json.loads(metadata.read_text())['debugger_execution_witness'] is False
    remote_work = args.remote_work or '/home/shisoft/.cache/wasmtime-gc-comparison'
    remote_run = remote_work + '/pmem-witness-results/' + run_id
    ssh = ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10', args.host]
    subprocess.run(ssh + ['mkdir -p -- ' + shlex.quote(remote_run)], check=True)
    script = Path(__file__).resolve()
    for src, name in ((script, script.name), (result / 'baseline-metadata.json', 'baseline-metadata.json'),
                      (result / 'baseline-instruction-sites.json', 'baseline-instruction-sites.json')):
        subprocess.run(['scp', '-q', str(src), args.host + ':' + remote_run + '/' + name], check=True)
    command = ['python3', remote_run + '/' + script.name, '--remote', '--remote-work', remote_work, '--remote-run', remote_run]
    p = logged(ssh + [shlex.join(command)], result / 'remote', timeout=1500)
    subprocess.run(['scp', '-qr', args.host + ':' + remote_run + '/.', str(result)], check=True)
    assert {str(p): digest(p) for p in (metadata, sites)} == original, 'original local baseline metadata changed'
    assert p.returncode == 0, p.stderr[-6000:]
    receipt = json.loads((result / 'receipt.json').read_text())
    assert receipt['successful'] and receipt['inputs'] == receipt['verified_after']
    write_json(result / 'artifact-sha256.json', {str(p.relative_to(result)): digest(p) for p in sorted(result.rglob('*')) if p.is_file() and p.name != 'artifact-sha256.json'})
    print(result)
    print(json.dumps(receipt['execution']['site_execution_lower_bounds']))


def main():
    here = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host', default='shisoft@192.168.89.253')
    parser.add_argument('--baseline-dir', default=str(here / 'pmem-results'))
    parser.add_argument('--results-dir', default=str(here / 'pmem-witness-results'))
    parser.add_argument('--remote-work')
    parser.add_argument('--remote', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--remote-run', help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.remote:
        remote_main(args)
    else:
        local_main(args)


if __name__ == '__main__':
    main()
