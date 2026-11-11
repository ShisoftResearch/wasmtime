"""Selective source/host provenance for native runners; never dumps environment."""
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess


def source_hashes(root):
    """HEAD-relative Rust changes, untracked Rust, and all Git-visible Cargo inputs."""
    def paths(arguments):
        output = subprocess.check_output(['git', *arguments], cwd=root)
        return {os.fsdecode(path) for path in output.split(b'\0') if path}

    rust = paths(['diff', '--name-only', '-z', 'HEAD', '--', '*.rs'])
    rust |= paths(['ls-files', '--others', '--exclude-standard', '-z', '--', '*.rs'])
    cargo = paths(['ls-files', '--cached', '--others', '--exclude-standard', '-z', '--',
                   'Cargo.toml', 'Cargo.lock', ':(glob)**/Cargo.toml', ':(glob)**/Cargo.lock'])
    result = {}
    for name in sorted(rust | cargo):
        path = root / name
        # Preserve deletion evidence as null instead of silently dropping it.
        result[name] = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
    return result


def filesystem_metadata(path):
    path = Path(path).resolve()
    probe = path
    while not probe.exists():
        probe = probe.parent
    result = {'path': str(path), 'probed_path': str(probe)}
    try:
        stats = os.statvfs(probe)
        result.update(device_id=probe.stat().st_dev, block_size=stats.f_bsize,
                      fragment_size=stats.f_frsize, total_bytes=stats.f_blocks * stats.f_frsize,
                      available_bytes=stats.f_bavail * stats.f_frsize)
    except OSError as error:
        result['statvfs_error'] = type(error).__name__
    try:
        command = ['findmnt', '--json', '--target', str(probe), '--output', 'TARGET,FSTYPE,MAJ:MIN']
        found = subprocess.run(command, capture_output=True, text=True, check=False)
        result['mount'] = json.loads(found.stdout)['filesystems'] if found.returncode == 0 else None
    except (OSError, ValueError, KeyError):
        result['mount'] = None
    return result


def host_metadata(root, target, log_dir, temporary):
    cpu_model = None
    memory_bytes = None
    try:
        for line in Path('/proc/cpuinfo').read_text().splitlines():
            key, _, value = line.partition(':')
            if key.strip() in ('model name', 'Hardware'):
                cpu_model = value.strip()
                break
    except OSError:
        pass
    try:
        for line in Path('/proc/meminfo').read_text().splitlines():
            if line.startswith('MemTotal:'):
                memory_bytes = int(line.split()[1]) * 1024
                break
    except (OSError, ValueError, IndexError):
        pass
    try:
        affinity = sorted(os.sched_getaffinity(0))
    except (AttributeError, OSError):
        affinity = None
    uname = platform.uname()
    return {
        'captured_utc': datetime.now(timezone.utc).isoformat(),
        'platform': {'system': uname.system, 'release': uname.release, 'version': uname.version,
                     'machine': uname.machine, 'node': uname.node, 'python': platform.python_version()},
        'machine': {'cpu_model': cpu_model, 'logical_cpu_count': os.cpu_count(),
                    'cpu_affinity': affinity, 'memory_total_bytes': memory_bytes},
        'filesystems': {name: filesystem_metadata(path) for name, path in
                        [('worktree', root), ('cargo_target', target),
                         ('logs', log_dir), ('temporary', temporary)]},
    }
