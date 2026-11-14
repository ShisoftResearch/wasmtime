#!/usr/bin/env python3
"""Repeatable data-loss qualification of an actual LazyFS mount.

Standalone: python3 qualification.py BINARY OUTPUT
Programmatic: run(binary: Path, output: Path) -> dict
Requires the sibling harness.LazyMount. No namespace/power-loss claims are made.
"""
from __future__ import annotations

import argparse
import json
from itertools import groupby
import os
from pathlib import Path
import re
import selectors
import subprocess
import sys
import time


# All probes keep their descriptor/mapping alive after reporting READY. LazyMount
# must stop the workload, kill/reap the daemon, then kill/reap the workload and
# detach: closing or flushing the mapping first would change the experiment.
_PROBE = r'''
import json, mmap, os, sys
path, mode = sys.argv[1:]
fd = os.open(path, os.O_RDWR)
mapping = None
if mode.startswith('mmap'):
    mapping = mmap.mmap(fd, 4096, flags=mmap.MAP_SHARED,
                        prot=mmap.PROT_READ | mmap.PROT_WRITE)
    mapping[:] = b'B' * 4096
    if mode not in ('mmap-unsynced', 'mmap-clear-cache-trap'):
        mapping.flush()  # msync(MS_SYNC), no explicit file fsync here
elif mode.startswith('torn-op-'):
    try:
        count = os.pwrite(fd, b'B' * 8192, 0)
    except OSError as error:
        print(json.dumps({'state': 'WRITE_ERROR', 'errno': error.errno}), flush=True)
    else:
        print(json.dumps({'state': 'WRITE_RETURNED', 'count': count}), flush=True)
    sys.stdin.readline()
    raise RuntimeError('torn probe released unexpectedly')
elif mode == 'pwrite-partial-repeated-sync':
    assert os.pwrite(fd, b'B' * 2048, 0) == 2048
    os.fsync(fd)
    os.fsync(fd)
    assert os.pwrite(fd, b'C' * 2048, 2048) == 2048
else:
    assert os.pwrite(fd, b'B' * 4096, 0) == 4096
if mode == 'pwrite-fdatasync':
    os.fdatasync(fd)
if mode in ('pwrite-synced', 'mmap-msync-fsync'):
    os.fsync(fd)
print(json.dumps({'state': 'READY', 'mode': mode}), flush=True)
if mode == 'fault-before-fsync':
    assert sys.stdin.readline().strip() == 'GO'
    try:
        os.fsync(fd)
    except OSError as error:
        print(json.dumps({'state': 'FSYNC_ERROR', 'errno': error.errno}), flush=True)
    else:
        print(json.dumps({'state': 'FSYNC_SUCCEEDED'}), flush=True)
# READ samples this SAME mapping; it never opens the mounted path again.
for command in sys.stdin:
    assert command.strip() == 'READ'
    assert mapping is not None
    current = mapping[:]
    print(json.dumps({'state': 'CURRENT', 'length': len(current),
                      'byte': current[:1].decode(),
                      'all_B': current == b'B' * 4096}), flush=True)
# No close/munmap and no voluntary interpreter shutdown before crash().
'''


def _message(process: subprocess.Popen, timeout: float = 20) -> dict:
    """Read one small JSON response with a bounded wait, including dead children."""
    assert process.stdout is not None
    with selectors.DefaultSelector() as ready:
        ready.register(process.stdout, selectors.EVENT_READ)
        if not ready.select(timeout):
            raise AssertionError(f'probe {process.pid} did not report within {timeout}s')
        line = process.stdout.readline()
    if not line:
        raise AssertionError(f'probe {process.pid} exited before reporting: {process.poll()}')
    return json.loads(line)


def _bytes_summary(data: bytes) -> dict:
    return {'length': len(data),
            'runs': [{'byte': chr(value), 'length': len(list(group))}
                     for value, group in groupby(data)]}


def _ops(mount) -> str:
    return Path(mount.ops).read_text(errors='replace')


def _trace(log: str) -> dict:
    """Retain full operation lines plus numeric byte ranges and fsync flags."""
    writes, fsyncs = [], []
    for line in log.splitlines():
        if 'lfs_write(' in line and '/data,' in line:
            match = re.search(r'size=(\d+),off=(\d+)', line)
            writes.append({'line': line,
                           'size': int(match[1]) if match else None,
                           'offset': int(match[2]) if match else None})
        if 'lfs_fsync(' in line and '/data,' in line:
            match = re.search(r'isdatasync=(\d+)', line)
            fsyncs.append({'line': line,
                           'isdatasync': int(match[1]) if match else None})
    return {'writes': writes, 'fsyncs': fsyncs}


def run(binary: Path, output: Path) -> dict:
    """Assert backing bytes and remounted bytes for each independent case.

    OUTPUT must be new, so old logs and backing files cannot qualify a new run.
    Failure writes partial results, cleans up through LazyMount, then propagates.
    """
    if __package__:
        from .harness import LazyMount
    else:
        from harness import LazyMount

    binary, output = Path(binary).resolve(), Path(output).resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {'binary': str(binary), 'cases': {},
              'scope': 'LazyFS data-cache daemon loss; namespace durability unqualified'}
    modes = ('pwrite-unsynced', 'pwrite-synced', 'mmap-unsynced',
             'mmap-msync', 'mmap-msync-fsync', 'fifo-clear', 'fault-before-fsync',
             'mmap-clear-cache-trap', 'wrong-path-fault',
             'torn-op-first', 'torn-op-second', 'pwrite-fdatasync',
             'pwrite-partial-repeated-sync')
    try:
        for mode in modes:
            mount = LazyMount(output / mode, binary)
            workload = None
            result = report['cases'][mode] = {'status': 'running'}
            try:
                mount.root.mkdir(parents=True, exist_ok=True)
                raw = mount.root / 'data'
                # Establish the baseline on the backing filesystem before FUSE
                # opens it; this is test preparation, not a durability assertion.
                with raw.open('wb') as baseline:
                    baseline.write(b'A' * (8192 if mode.startswith('torn-op-') else 4096))
                    baseline.flush()
                    os.fsync(baseline.fileno())
                mount.start()
                if mode in ('fault-before-fsync', 'wrong-path-fault') or mode.startswith('torn-op-'):
                    # Mount readiness can precede the worker's open(O_RDWR).
                    # Wait for its explicit readiness before nonblocking writes.
                    deadline = time.monotonic() + 20
                    while 'waiting for fault commands' not in _ops(mount):
                        assert mount.process.poll() is None, 'daemon exited during readiness'
                        if time.monotonic() >= deadline:
                            raise AssertionError('fault worker readiness timeout')
                        time.sleep(.01)
                    # arm() supplies the serialized control barrier. No workload
                    # writes exist yet, so a control barrier cannot discard them.
                    if mode.startswith('torn-op-'):
                        persist = 1 if mode == 'torn-op-first' else 2
                        mount.arm(f'lazyfs::torn-op::file={raw}::occurrence=1::parts=2::persist={persist}')
                    else:
                        target = '.*/data' if mode == 'fault-before-fsync' else '.*/never-target'
                        mount.arm('lazyfs::crash::timing=before::op=fsync::from_rgx=' + target)
                    result['arming_barrier'] = 'LazyMount.arm returned'
                probe_mode = {'fifo-clear': 'pwrite-unsynced',
                              'mmap-clear-cache-trap': 'mmap-unsynced',
                              'wrong-path-fault': 'fault-before-fsync'}.get(mode, mode)
                stderr = (output / mode / 'probe.stderr').open('w')
                try:
                    workload = subprocess.Popen(
                        [sys.executable, '-u', '-c', _PROBE,
                         str(mount.mount / 'data'), probe_mode],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        stderr=stderr, text=True, bufsize=1)
                finally:
                    stderr.close()
                result['ready'] = _message(workload)
                if mode.startswith('torn-op-'):
                    assert result['ready']['state'] == 'WRITE_ERROR', result
                    result['injected_daemon_returncode'] = mount.process.wait(timeout=20)
                    assert result['injected_daemon_returncode'] == -9, result
                else:
                    assert result['ready']['state'] == 'READY', result
                if mode in ('fifo-clear', 'mmap-clear-cache-trap'):
                    assert raw.read_bytes() == b'A' * 4096
                    mount.clear()  # waits for finished::clear-cache completion
                    result['completion_barrier'] = 'LazyMount.clear returned'
                if mode == 'mmap-clear-cache-trap':
                    assert raw.read_bytes() == b'A' * 4096
                    assert workload.stdin is not None
                    workload.stdin.write('READ\n')
                    workload.stdin.flush()
                    result['same_mapping_after_clear'] = _message(workload)
                    assert result['same_mapping_after_clear'] == {
                        'state': 'CURRENT', 'length': 4096, 'byte': 'B', 'all_B': True}, result
                    result['mapping_is_recovery_oracle'] = False
                if mode in ('fault-before-fsync', 'wrong-path-fault'):
                    assert workload.stdin is not None
                    workload.stdin.write('GO\n')
                    workload.stdin.flush()
                    result['fault_response'] = _message(workload)
                    if mode == 'fault-before-fsync':
                        assert result['fault_response']['state'] == 'FSYNC_ERROR', result
                        result['injected_daemon_returncode'] = mount.process.wait(timeout=20)
                        assert result['injected_daemon_returncode'] == -9, result
                    else:
                        assert result['fault_response']['state'] == 'FSYNC_SUCCEEDED', result
                        try:
                            mount.process.wait(timeout=2)
                        except subprocess.TimeoutExpired:
                            pass
                        else:
                            raise AssertionError('wrong-path rule unexpectedly killed daemon')
                        assert workload.poll() is None, 'held child exited unexpectedly'
                        result['fault_triggered'] = False
                        result['valid_injected_crash'] = False
                        result['daemon_alive_after_seconds'] = 2
                expected = b'B' if mode in (
                    'pwrite-synced', 'mmap-msync', 'mmap-msync-fsync', 'wrong-path-fault', 'pwrite-fdatasync') else b'A'
                expected_bytes = expected * 4096
                if mode == 'torn-op-first':
                    expected_bytes = b'B' * 4096 + b'A' * 4096
                elif mode == 'torn-op-second':
                    expected_bytes = b'A' * 4096 + b'B' * 4096
                elif mode == 'pwrite-partial-repeated-sync':
                    expected_bytes = b'B' * 2048 + b'A' * 2048
                result['expected'] = _bytes_summary(expected_bytes)
                before = raw.read_bytes()
                result['raw_before_crash'] = _bytes_summary(before)
                assert before == expected_bytes, result
                mount.crash(workload)
                workload = None
                result['daemon_returncode'] = mount.process.returncode
                log = _ops(mount)
                (output / mode / 'qualified-operations.log').write_text(log)
                result['trace'] = _trace(log)
                writes = result['trace']['writes']
                fsyncs = result['trace']['fsyncs']
                if mode not in ('mmap-unsynced', 'mmap-clear-cache-trap'):
                    assert writes, f'no target write trace: {mode}'
                    assert all(w['size'] is not None and w['offset'] is not None
                               for w in writes), result
                if mode in ('pwrite-unsynced', 'fifo-clear', 'mmap-unsynced',
                            'mmap-clear-cache-trap'):
                    assert not fsyncs, result
                if mode == 'pwrite-fdatasync':
                    assert [f['isdatasync'] for f in fsyncs] == [1], result
                if mode == 'pwrite-partial-repeated-sync':
                    assert [f['isdatasync'] for f in fsyncs] == [0, 0], result
                    assert [(w['size'], w['offset']) for w in writes] == [(2048, 0), (2048, 2048)], result
                if mode == 'mmap-msync':
                    assert all(f['isdatasync'] == 1 for f in fsyncs), result
                if mode in ('mmap-msync', 'mmap-msync-fsync'):
                    assert any(f['isdatasync'] == 1 for f in fsyncs), result
                    lines = log.splitlines()
                    assert lines.index(writes[0]['line']) < lines.index(fsyncs[0]['line']), result
                if mode in ('pwrite-synced', 'mmap-msync-fsync', 'wrong-path-fault'):
                    assert any(f['isdatasync'] == 0 for f in fsyncs), result
                mount.start()  # same root, fresh daemon and FUSE kernel cache
                recovered = (mount.mount / 'data').read_bytes()
                result['fresh_mount'] = _bytes_summary(recovered)
                assert recovered == expected_bytes, result
                assert raw.read_bytes() == expected_bytes, result
                result['status'] = 'passed'
            except BaseException as error:
                result['status'] = 'failed'
                result['error'] = f'{type(error).__name__}: {error}'
                raise
            finally:
                mount.crash(workload)
        report['status'] = 'passed'
        return report
    finally:
        (output / 'qualification.json').write_text(json.dumps(report, indent=2) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('output', type=Path)
    options = parser.parse_args()
    print(json.dumps(run(options.binary, options.output), indent=2))
