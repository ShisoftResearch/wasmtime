#!/usr/bin/env python3
"""Process and mount boundaries for a real, pinned LazyFS instance.

Backing bytes model the surviving domain. This does not crash the host or
simulate directory/namespace durability. Never gracefully unmount a faulted
instance: its cache and the kernel's old FUSE superblock must be discarded.
"""
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import time

CACHE = Path.home() / '.cache/wasmtime-lazyfs-failures'


def sha(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def save(path, value):
    Path(path).write_text(json.dumps(value, indent=2) + '\n')


def wait_until(predicate, timeout, message):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = predicate()
        if result:
            return result
        time.sleep(.02)
    raise TimeoutError(message)


def mount_entry(path):
    # Experimental paths are private, absolute, and contain no whitespace.
    for line in Path('/proc/self/mountinfo').read_text().splitlines():
        if line.split()[4] == str(path):
            return line
    return None


def stop_workload(process):
    if process is None or process.poll() is not None:
        return
    os.kill(process.pid, signal.SIGSTOP)

    def stopped():
        if process.poll() is not None:
            return True
        try:
            states = [p.read_text().split('State:', 1)[1].splitlines()[0].strip()
                      for p in Path(f'/proc/{process.pid}/task').glob('*/status')]
        except (FileNotFoundError, ProcessLookupError):
            # A task may disappear between /proc enumeration and status read.
            # Retry the whole snapshot unless the process itself was reaped.
            return process.poll() is not None
        return bool(states) and all(s.startswith(('T', 't')) for s in states)

    wait_until(stopped, 10, 'all workload threads did not stop')


class LazyMount:
    def __init__(self, case, binary, injection=None):
        self.case = Path(case).resolve()
        self.binary = Path(binary).resolve()
        if not self.case.is_relative_to(CACHE.resolve()):
            raise ValueError('experiment must be inside the private LazyFS cache')
        if any(c in str(self.case) for c in ',\n\t '):
            raise ValueError('experiment path cannot contain whitespace or commas')
        self.root = self.case / 'root'
        self.mount = self.case / 'mnt'
        self.root.mkdir(parents=True, exist_ok=True)
        self.mount.mkdir(exist_ok=True)
        self.injection = injection or []
        self.process = None
        self.generation = 0
        self.completion = None
        self.output = None
        self.lifecycle = []

    def _event(self, name, **fields):
        self.lifecycle.append(dict(event=name, monotonic=time.monotonic(), **fields))
        save(self.case / 'lifecycle.json', self.lifecycle)

    def start(self):
        if self.process is not None and self.process.poll() is None:
            raise RuntimeError('old daemon is still running')
        if mount_entry(self.mount):
            raise RuntimeError('old FUSE superblock has not been detached')
        self.generation += 1
        self.ops = self.case / f'operations-{self.generation}.log'
        self.fifo = self.case / f'faults-{self.generation}'
        self.completed_fifo = self.case / f'completed-{self.generation}'
        config = self.case / f'config-{self.generation}.toml'
        text = (f'[faults]\nfifo_path={json.dumps(str(self.fifo))}\n'
                f'fifo_path_completed={json.dumps(str(self.completed_fifo))}\n'
                '[cache]\napply_eviction=false\n[cache.simple]\n'
                'custom_size="256MB"\nblocks_per_page=1\n[filesystem]\n'
                f'log_all_operations=true\nlogfile={json.dumps(str(self.ops))}\n')
        for fault in self.injection:
            text += '\n[[injection]]\n'
            text += ''.join(f'{key}={json.dumps(value)}\n' for key, value in fault.items())
        config.write_text(text)
        # Upstream rejects a config argument containing the substring "-o".
        # A short relative filename avoids misparsing e.g. campaign-offset/.
        argv = [str(self.binary), str(self.mount), '--config-path', config.name,
                '-o', 'modules=subdir', '-o', 'subdir=' + str(self.root), '-f', '-s']
        self.output = (self.case / f'daemon-{self.generation}.log').open('w')
        cwd = self.case
        self.process = subprocess.Popen(argv, cwd=cwd, stdout=self.output,
                                        stderr=subprocess.STDOUT)
        self._event('daemon-start', pid=self.process.pid, argv=argv, cwd=str(cwd))

        def ready():
            if self.process.poll() is not None:
                raise RuntimeError('LazyFS exited before mounting: ' +
                                   (self.case / f'daemon-{self.generation}.log').read_text()[-4000:])
            return self.completed_fifo.exists() and self.fifo.exists() and mount_entry(self.mount)

        entry = wait_until(ready, 20, 'LazyFS mount/control readiness timeout')
        if ' - fuse.' not in entry and ' - fuse ' not in entry:
            raise RuntimeError('not a real FUSE mount: ' + entry)
        # The worker opens O_WRONLY before servicing commands. Keep a reader
        # present throughout this generation, including while arming faults.
        self.completion = os.open(self.completed_fifo, os.O_RDWR | os.O_NONBLOCK)
        self._event('mount-ready', mountinfo=entry)
        return self

    def command(self, command):
        # Pinned worker reads at most 255 bytes and replaces its final byte.
        # Keep a complete newline-terminated command inside one short read.
        if '\n' in command or len(command.encode()) + 1 > 255:
            raise ValueError('one short FIFO command per write is required')
        fd = os.open(self.fifo, os.O_WRONLY | os.O_NONBLOCK)
        try:
            data = (command + '\n').encode()
            if os.write(fd, data) != len(data):
                raise RuntimeError('short control write')
        finally:
            os.close(fd)
        self._event('control-write', command=command)

    def wait_log(self, text, offset=0, timeout=15):
        def observed():
            if self.ops.exists():
                with self.ops.open() as log:
                    log.seek(offset)
                    found = log.read()
                if text in found:
                    return found
            if self.process.poll() is not None:
                raise RuntimeError('daemon exited before control acknowledgment: ' + text)
            return None
        return wait_until(observed, timeout, 'missing LazyFS log acknowledgment: ' + text)

    def arm(self, command):
        if command.startswith('lazyfs::crash::'):
            marker = '[lazyfs.faults.worker]: received: VALID crash fault:'
        elif command.startswith('lazyfs::torn-op::'):
            marker = f"[lazyfs.faults.worker]: configured successfully '{command}'"
        else:
            raise ValueError('arm supports crash and torn-op commands only')
        offset = self.ops.stat().st_size if self.ops.exists() else 0
        self.command(command)
        self.wait_log(marker, offset)
        # VALID is printed BEFORE insertion. A separate worker command's
        # processing log is the installation barrier, not an arbitrary delay.
        offset = self.ops.stat().st_size
        self.command('lazyfs::display-cache-usage')
        self.wait_log("received 'lazyfs::display-cache-usage'", offset)
        self._event('fault-installed', command=command)

    def clear(self):
        while True:
            try:
                if not os.read(self.completion, 4096):
                    break
            except BlockingIOError:
                break
        self.command('lazyfs::clear-cache')
        deadline = time.monotonic() + 15
        data = b''
        while time.monotonic() < deadline:
            if select.select([self.completion], [], [], .1)[0]:
                data += os.read(self.completion, 4096)
                if b'finished::clear-cache\n' in data:
                    self._event('clear-completed')
                    return
        raise TimeoutError('clear-cache completion missing')

    def crash(self, workload=None):
        stop_workload(workload)
        self._event('workload-quiescent', pid=workload.pid if workload else None)
        if self.process is not None:
            if self.process.poll() is None:
                self.process.kill()
            self.process.wait(timeout=15)
            self._event('daemon-reaped', returncode=self.process.returncode)
        if workload is not None:
            if workload.poll() is None:
                workload.kill()
            workload.wait(timeout=15)
            self._event('workload-reaped', returncode=workload.returncode)
            if workload.stdin:
                workload.stdin.close()
        if self.completion is not None:
            os.close(self.completion)
            self.completion = None
        if self.output is not None:
            self.output.close()
            self.output = None
        if mount_entry(self.mount):
            result = subprocess.run(['fusermount3', '-uz', str(self.mount)],
                                    capture_output=True, text=True, timeout=15)
            if result.returncode:
                raise RuntimeError('cannot discard old mount: ' + result.stderr)
        if mount_entry(self.mount):
            raise RuntimeError('old FUSE superblock survived detach')
        self._event('old-mount-detached')
        # Faults belong to exactly one daemon generation, including static ones.
        self.injection = []


class Fixture:
    NAME = 'runtime::transaction::cxl_failure_tests::cxl_native_guest_fixture'

    def __init__(self, binary, store, action, output, *, gate=True, hold=True, blocks=64):
        self.output = Path(output)
        self.log = self.output.open('w')
        self.action = action
        env = dict(os.environ, CXL_GUEST_STORE_DIR=str(store), CXL_GUEST_ACTION=action,
                   CXL_GUEST_BACKEND='file', CXL_GUEST_LOG_BLOCKS=str(blocks),
                   CXL_GUEST_HOLD='1' if hold else '0',
                   WASMTIME_STORAGE_FIXTURE_WAIT_FOR_GO='1' if gate else '0')
        argv = [str(binary), '--ignored', '--exact', self.NAME, '--nocapture', '--test-threads=1']
        self.process = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=self.log,
                                        stderr=subprocess.STDOUT, env=env)
        save(self.output.with_suffix('.launch.json'),
             dict(argv=argv, environment={k: v for k, v in env.items()
                                         if k.startswith(('CXL_GUEST_', 'WASMTIME_STORAGE_FIXTURE_'))},
                  binary_sha256=sha(binary), pid=self.process.pid))

    def text(self):
        return self.output.read_text(errors='replace')

    def wait(self, marker, timeout=120):
        def observed():
            text = self.text()
            if marker in text:
                return text
            if self.process.poll() is not None:
                raise RuntimeError(f'fixture exited before {marker}: {text[-5000:]}')
            return None
        return wait_until(observed, timeout, 'fixture timeout: ' + marker)

    def ready(self):
        text = self.wait('STORAGE_FIXTURE_WAITING_FOR_GO')
        if 'BACKEND_VERIFIED backend=file cleanup=FileBacked' not in text:
            raise RuntimeError('real checked FileBacked backend not verified')
        return text

    def go(self):
        self.process.stdin.write(b'GO\n')
        self.process.stdin.flush()

    def ack(self, value=None, timeout=120):
        marker = f'ACK action={self.action} value='
        if value is not None:
            marker += str(value)
        return self.wait(marker, timeout)

    def close(self):
        self.log.close()
