#!/usr/bin/env python3
"""Archive finished Optane campaign evidence on the witness host (no SSH).

Run only after campaigns, verification and profile processing have stopped.
Default root: /home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113.
Outputs: native-evidence.tar.gz, native-evidence-index.json,
         archive-verification.json. Existing outputs are never overwritten.

Only regular evidence files are collected. Source/toolchain/target/storage
subtrees, build*/bin, ELF files, native object archives, tar input/nested
archives, symlinks, FIFOs and other special files are excluded. In particular,
*.log, compressed logs, perf.data, stacks, JIT .bin/maps, JSON inventories,
controller/build/analysis scripts and failure trails are not extension-filtered.
The generated index is embedded in the archive; it indexes payload files, not
itself. Each hardlink pathname has a size/SHA entry and verified link metadata.

This script launches no remote commands, builds, benchmarks or subprocesses.
"""
from __future__ import annotations

import argparse
import datetime as dt
import gzip
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import sys
import tarfile
import time

DEFAULT_ROOT = Path('/home/shisoft/.cache/wasmtime-offset-read-cost-optane-20261113')
ARCHIVE = 'native-evidence.tar.gz'
INDEX = 'native-evidence-index.json'
VERIFY = 'archive-verification.json'
LOCK = '.native-evidence.lock'
SKIP_DIRS = {'src', 'wasm-tools-transaction', 'toolchain', 'target', 'store',
             'stores', 'data', '__pycache__', '.git'}
TAR_INPUT = re.compile(r'(?:\.tar(?:\..+)?|\.(?:tgz|tbz2?|txz|tzst|tlz|taz))$', re.I)
BLOCK = 1024 * 1024


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def digest_stream(stream):
    h = hashlib.sha256(); size = 0
    for block in iter(lambda: stream.read(BLOCK), b''):
        h.update(block); size += len(block)
    return size, h.hexdigest()


def file_digest(path):
    with path.open('rb') as stream:
        return digest_stream(stream)


def token(st):
    return (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)


def generated(name):
    return name in {ARCHIVE, INDEX, VERIFY, LOCK} or name.startswith('.native-evidence-')


def writable_inodes():
    """Only metadata is inspected, including writers through other hardlinks."""
    writers = {}; inaccessible = 0
    for fd in (1, 2):
        try:
            st = os.fstat(fd)
            writers.setdefault((st.st_dev, st.st_ino), set()).add(os.getpid())
        except OSError:
            pass
    for process in Path('/proc').iterdir():
        if not process.name.isdecimal():
            continue
        try:
            descriptors = list((process / 'fd').iterdir())
        except (PermissionError, FileNotFoundError, ProcessLookupError):
            inaccessible += 1; continue
        for descriptor in descriptors:
            try:
                info = (process / 'fdinfo' / descriptor.name).read_text()
                flags = next(int(line.split()[1], 8) for line in info.splitlines()
                             if line.startswith('flags:'))
                if flags & os.O_ACCMODE not in (os.O_WRONLY, os.O_RDWR):
                    continue
                st = descriptor.stat()
                if stat.S_ISREG(st.st_mode):
                    writers.setdefault((st.st_dev, st.st_ino), set()).add(int(process.name))
            except (OSError, ValueError, StopIteration):
                continue
    return writers, inaccessible


def inventory(root, own_inode, excluded_writers):
    files = {}; excluded = []
    for directory, directories, names in os.walk(root, topdown=True, followlinks=False,
                                                 onerror=lambda error: (_ for _ in ()).throw(error)):
        base = Path(directory); relative = base.relative_to(root)
        for name in sorted(list(directories)):
            path = base / name; rel = path.relative_to(root).as_posix()
            st = path.lstat()
            reason = None
            if name.lower() in SKIP_DIRS:
                reason = 'source/toolchain/build/storage/cache subtree'
            elif name.lower() == 'bin' and any(p.lower().startswith('build') for p in relative.parts):
                reason = 'build*/bin subtree'
            elif stat.S_ISLNK(st.st_mode):
                reason = 'directory symlink (not followed)'
            if reason:
                directories.remove(name); excluded.append({'path': rel + '/', 'reason': reason})
        directories.sort()
        for name in sorted(names):
            path = base / name; rel = path.relative_to(root).as_posix(); st = path.lstat()
            key = (st.st_dev, st.st_ino); reason = None
            if generated(name):
                reason = 'archiver output/temporary/lock (no recursive capture)'
            elif key == own_inode:
                reason = 'archiver itself'
            elif stat.S_ISLNK(st.st_mode):
                reason = 'symlink (not followed)'
            elif not stat.S_ISREG(st.st_mode):
                reason = 'FIFO/socket/device/other special file'
            elif name.lower() in {'log', 'memory', 'log.module'}:
                reason = 'raw persistent storage file'
            elif TAR_INPUT.search(name):
                reason = 'tar input/nested archive (compiler/parser or recursive container)'
            elif path.suffix.lower() in {'.a', '.rlib'}:
                reason = 'native object archive'
            elif key in excluded_writers:
                reason = 'open for writing by PID(s) ' + ','.join(map(str, sorted(excluded_writers[key])))
            else:
                with path.open('rb') as stream:
                    if stream.read(4) == b'\x7fELF':
                        reason = 'native ELF (including executables/shared/object files)'
            if reason:
                excluded.append({'path': rel, 'reason': reason})
            else:
                files[rel] = token(st)
    return files, excluded


def safe_member(name):
    path = PurePosixPath(name)
    return bool(name) and not path.is_absolute() and '..' not in path.parts and path.as_posix() == name


def verify_archive(archive, index_bytes, index):
    expected = index['files']; checked = []; hardlinks = 0; regular = 0
    # Consume the entire gzip stream, including its CRC/trailer, independently.
    with gzip.open(archive, 'rb') as stream:
        while stream.read(BLOCK):
            pass
    before = file_digest(archive)
    with tarfile.open(archive, 'r:gz') as tar:
        members = tar.getmembers(); by_name = {}
        for member in members:
            require(safe_member(member.name), 'unsafe archive pathname: ' + member.name)
            require(member.name not in by_name, 'duplicate archive member: ' + member.name)
            require(member.isfile() or member.islnk(), 'non-regular archive member: ' + member.name)
            by_name[member.name] = member
        require(set(by_name) == set(expected) | {INDEX}, 'archive/index membership mismatch')
        generated_index = tar.extractfile(by_name[INDEX])
        require(generated_index is not None, 'embedded index missing')
        with generated_index:
            require(generated_index.read() == index_bytes, 'embedded/external index bytes differ')
        cache = {}
        for name, record in sorted(expected.items()):
            member = by_name[name]
            require(member.size == record['archive_header_size'], 'tar header size differs: ' + name)
            require(('hardlink' if member.islnk() else 'file') == record['archive_type'],
                    'tar entry type differs: ' + name)
            resolved = member; seen = set()
            while resolved.islnk():
                require(resolved.name not in seen, 'hardlink cycle: ' + name)
                seen.add(resolved.name)
                require(safe_member(resolved.linkname) and resolved.linkname in expected,
                        'unsafe/missing hardlink target: ' + name)
                resolved = by_name[resolved.linkname]
            require(resolved.isfile(), 'hardlink does not resolve to file: ' + name)
            if member.islnk():
                hardlinks += 1
                require(member.linkname == record['linkname'], 'hardlink target differs: ' + name)
            else:
                regular += 1
            if resolved.name not in cache:
                stream = tar.extractfile(resolved)
                require(stream is not None, 'cannot read archived member: ' + name)
                with stream:
                    cache[resolved.name] = digest_stream(stream)
            size, digest = cache[resolved.name]
            require(size == record['size'] and digest == record['sha256'], 'member bytes differ: ' + name)
            checked.append({'path': name, 'size': size, 'sha256': digest,
                            'archive_type': record['archive_type'], 'resolved_file': resolved.name})
    after = file_digest(archive)
    require(before == after, 'archive changed during verification')
    return {'archive_size': after[0], 'archive_sha256': after[1], 'verified_files': len(checked),
            'regular_members': regular, 'hardlink_members': hardlinks,
            'payload_path_bytes': sum(r['size'] for r in expected.values()),
            'unique_archived_payload_bytes': sum(size for size, digest in cache.values()),
            'verified_index_sha256': hashlib.sha256(index_bytes).hexdigest(),
            'gzip_crc_checked': True, 'members': checked}


def run(root):
    root = root.resolve(strict=True); require(root.is_dir(), 'root is not a directory')
    archive = root / ARCHIVE; external_index = root / INDEX; verification = root / VERIFY
    require(not any(p.exists() for p in (archive, external_index, verification)),
            'archiver output already exists; preserve it before another invocation')
    lock = root / LOCK
    lock_fd = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    temp = root / f'.native-evidence-{os.getpid()}.tar.gz.tmp'
    result = {'schema': 'optane-native-evidence-verification-v1', 'ok': False,
              'root': str(root), 'archive': str(archive), 'index': str(external_index),
              'started_utc': dt.datetime.now(dt.timezone.utc).isoformat(),
              'run_after_campaign_verification_profile_processing': True}
    try:
        os.write(lock_fd, (str(os.getpid()) + '\n').encode())
        own = Path(__file__).resolve().stat(); own_inode = (own.st_dev, own.st_ino)
        writers, inaccessible = writable_inodes()
        files, exclusions = inventory(root, own_inode, writers)
        require(bool(files), 'no regular evidence files found')
        records = {}; hashes = {}
        for name, original in sorted(files.items()):
            path = root / name
            require(token(path.stat()) == original, 'input changed before hashing: ' + name)
            if original not in hashes:
                hashes[original] = file_digest(path)
            size, digest = hashes[original]
            require(token(path.stat()) == original and size == original[2], 'input changed while hashing: ' + name)
            st = path.stat()
            records[name] = {'size': size, 'sha256': digest, 'mtime_ns': st.st_mtime_ns,
                             'mode': stat.S_IMODE(st.st_mode), 'source_device': st.st_dev,
                             'source_inode': st.st_ino}
        index = {'schema': 'optane-native-evidence-index-v1', 'root': str(root),
                 'created_utc': dt.datetime.now(dt.timezone.utc).isoformat(),
                 'archiver_sha256': file_digest(Path(__file__).resolve())[1],
                 'index_scope': 'all payload pathnames; generated embedded index excludes itself',
                 'files': records, 'excluded': exclusions,
                 'writer_detection': {'inaccessible_process_fd_directories': inaccessible,
                                      'limitation': 'only visible /proc descriptors can be inspected; input stability is also checked'},
                 'storage_claim': 'evidence packaging only; no DAX/CLWB/persistence claim'}
        with temp.open('xb') as raw:
            with gzip.GzipFile(filename='', mode='wb', fileobj=raw, mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode='w', format=tarfile.PAX_FORMAT,
                                  dereference=False) as tar:
                    for name, original in sorted(files.items()):
                        path = root / name
                        require(token(path.stat()) == original, 'input changed before archiving: ' + name)
                        tar.add(path, arcname=name, recursive=False)
                        member = tar.members[-1]
                        require(member.isfile() or member.islnk(), 'input changed file type: ' + name)
                        records[name].update(archive_type='hardlink' if member.islnk() else 'file',
                                             archive_header_size=member.size)
                        if member.islnk():
                            records[name]['linkname'] = member.linkname
                        require(token(path.stat()) == original, 'input changed while archiving: ' + name)
                    index_bytes = (json.dumps(index, indent=2, sort_keys=True) + '\n').encode()
                    info = tarfile.TarInfo(INDEX); info.size = len(index_bytes); info.mode = 0o644
                    info.mtime = int(time.time()); tar.addfile(info, io.BytesIO(index_bytes))
            raw.flush(); os.fsync(raw.fileno())
        # Re-scan after all reads. New/removed/replaced/modified inputs fail;
        # generated outputs and the archiver's own log descriptors stay excluded.
        final_files, _ = inventory(root, own_inode, writers)
        require(final_files == files, 'input file set or metadata changed during archive creation')
        with external_index.open('xb') as stream:
            stream.write(index_bytes); stream.flush(); os.fsync(stream.fileno())
        # Publish without replacing a previous archive, even under a race.
        os.link(temp, archive); temp.unlink()
        result.update(verify_archive(archive, index_bytes, index))
        # Final source tokens catch mutation occurring while archive verification ran.
        for name, original in files.items():
            require(token((root / name).stat()) == original, 'input changed during verification: ' + name)
        result.update(ok=True, index_size=len(index_bytes), excluded_entries=len(exclusions),
                      source_stability_checked=True, archiver_sha256=index['archiver_sha256'])
        return result
    except BaseException as error:
        result['error'] = f'{type(error).__name__}: {error}'
        result['temporary_archive'] = str(temp) if temp.exists() else None
        if archive.exists():
            result['archive_size'], result['archive_sha256'] = file_digest(archive)
        raise
    finally:
        result['finished_utc'] = dt.datetime.now(dt.timezone.utc).isoformat()
        try:
            with verification.open('x') as stream:
                json.dump(result, stream, indent=2, sort_keys=True); stream.write('\n')
                stream.flush(); os.fsync(stream.fileno())
        finally:
            os.close(lock_fd); lock.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=DEFAULT_ROOT)
    args = parser.parse_args()
    result = run(args.root)
    print(json.dumps({key: result[key] for key in ('ok', 'archive', 'index', 'verified_files',
                                                  'hardlink_members', 'archive_size', 'archive_sha256')},
                     sort_keys=True))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(json.dumps({'ok': False, 'error': f'{type(error).__name__}: {error}'}), file=sys.stderr)
        raise SystemExit(1)
