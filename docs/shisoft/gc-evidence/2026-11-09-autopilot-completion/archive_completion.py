#!/usr/bin/env python3
"""Freeze completed GC evidence; never run Cargo or manufacture missing results.

Run only after the parent freezes the cache and compiled inputs. An existing
destination is never overwritten. --check-only checks required file presence
without archiving or claiming evidence verification. All cache logs and JSONL
files are gzipped losslessly; raw perf recordings are deliberately excluded.
"""
import argparse
import gzip
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import verify_evidence as verifier

DEFAULT_SOURCE = Path('/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/gc-interleaving')
DESTINATION = Path('docs/shisoft/gc-evidence/2026-11-09-autopilot-completion')
ALLOWED = {'.py', '.json', '.jsonl', '.log', '.md', '.txt', '.gz', '.report'}


def json_bytes(value):
    return (json.dumps(value, indent=2, sort_keys=True) + '\n').encode('utf-8')


def required_files():
    names = {'runs.jsonl', 'launches.jsonl', 'run_check.py', 'run_jobs.py', 'bind_sources.py',
             'archive_completion.py', 'verify_evidence.py',
             'final-negative-controls.json', 'final-negative-controls.log',
             'smoke-phases.log', 'smoke-phases-audit.log'}
    for label in verifier.QUALIFIED:
        names.update(label + suffix for suffix in ('.jsonl', '-audit.json', '-audit.md'))
    for label in verifier.FINAL + verifier.SUITES:
        names.update(label + suffix for suffix in ('.log', '-compiled-sources.json'))
    return names


def excluded_perf(path):
    return verifier.raw_perf_name(path.name)


def inventory(cache):
    files, excluded = {}, []
    for path in sorted(cache.iterdir()):
        if path.name == '__pycache__':
            continue
        verifier.check(path.is_file() and not path.is_symlink(),
                       'cache must contain regular files only: ' + str(path))
        if excluded_perf(path):
            excluded.append({'name': path.name, 'bytes': path.stat().st_size,
                             'reason': 'raw_perf_recording_diagnostic_nonqualification_not_archived'})
            continue
        verifier.check(path.suffix in ALLOWED, 'unrecognized cache artifact: ' + path.name)
        verifier.safe_name(path.name)
        files[path.name] = path
    return files, excluded


def preflight(cache, source_root):
    missing = sorted(name for name in required_files() if not (cache / name).is_file())
    missing += [str(Path('tests/transaction_gc_measurements') / name)
                for name in verifier.SOURCE_FILES
                if not (source_root / 'tests/transaction_gc_measurements' / name).is_file()]
    verifier.check(not missing, 'completion is not frozen; required files missing:\n  ' + '\n  '.join(missing))
    files, excluded = inventory(cache)
    for name in verifier.SOURCE_FILES:
        verifier.check(name not in files, 'cache/frozen-source basename collision: ' + name)
        files[name] = source_root / 'tests/transaction_gc_measurements' / name
    return files, excluded


def signature(path):
    stat = path.stat()
    return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns


def archive(cache, source_root, destination):
    files, excluded = preflight(cache, source_root)
    verifier.check(not destination.exists(), 'archive destination already exists: ' + str(destination))
    # Refuse use of a cache containing different helper implementations.
    for name in ('archive_completion.py', 'verify_evidence.py'):
        verifier.check((cache / name).read_bytes() == (Path(__file__).resolve().parent / name).read_bytes(),
                       'cache helper differs from executing helper: ' + name)
    baseline = {name: signature(path) for name, path in files.items()}
    head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=source_root, text=True).strip()
    status = subprocess.check_output(['git', 'status', '--porcelain=v1'], cwd=source_root, text=True)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.autopilot-completion-', dir=destination.parent) as temporary:
        stage = Path(temporary) / 'archive'
        stage.mkdir()
        originals, hashes = {}, {}
        for name, source in files.items():
            compress = name.endswith(('.log', '.jsonl'))
            artifact = name + ('.gz' if compress else '')
            verifier.check(artifact not in hashes and artifact not in ('index.json', 'runs.json'),
                           'artifact basename collision: ' + artifact)
            target = stage / artifact
            with source.open('rb') as src, target.open('wb') as raw_dst:
                if compress:
                    with gzip.GzipFile(filename='', mode='wb', fileobj=raw_dst, mtime=0) as dst:
                        shutil.copyfileobj(src, dst, length=1024 * 1024)
                else:
                    shutil.copyfileobj(src, raw_dst, length=1024 * 1024)
            verifier.check(signature(source) == baseline[name], 'source changed while copying: ' + name)
            opener = gzip.open if compress else open
            with opener(target, 'rb') as stream:
                digest, size = verifier.stream_hash(stream)
            verifier.check(verifier.file_hash(source) == digest, 'source changed while hashing: ' + name)
            originals[artifact] = {'original_name': name, 'sha256': digest, 'bytes': size,
                                   'compression': 'gzip' if compress else 'none',
                                   'origin': 'frozen_test_source' if name in verifier.SOURCE_FILES else 'cache'}
            hashes[artifact] = verifier.file_hash(target)
        evidence = verifier.Evidence(stage, originals)
        summary = verifier.summarize(evidence, str(source_root))
        verifier.compare_current_sources(summary['feature_profile_groups'], source_root)
        (stage / 'runs.json').write_bytes(json_bytes(summary))
        hashes['runs.json'] = verifier.file_hash(stage / 'runs.json')
        index = {'format': verifier.SCHEMA, 'files_sha256': hashes, 'originals': originals,
                 'source_root_at_freeze': str(source_root), 'source_head_informational': head,
                 'source_status_informational': status, 'excluded': excluded,
                 'compiled_inputs_match_at_freeze': True,
                 'executable_reconstruction_claim': False}
        (stage / 'index.json').write_bytes(json_bytes(index))
        # Publish only a verified archive, using the same portable verification path.
        verifier.verify(stage, current_source_root=source_root)
        current, current_excluded = preflight(cache, source_root)
        verifier.check(set(current) == set(files) and current_excluded == excluded,
                       'cache inventory changed during freeze')
        for name, path in current.items():
            verifier.check(signature(path) == baseline[name], 'source changed during freeze: ' + name)
            artifact = evidence.by_name[name]
            verifier.check(verifier.file_hash(path) == originals[artifact]['sha256'],
                           'source content changed during freeze: ' + name)
        verifier.compare_current_sources(summary['feature_profile_groups'], source_root)
        verifier.check(not destination.exists(), 'destination appeared during freeze')
        stage.rename(destination)
    print('Archived verified completion evidence to ' + str(destination))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cache-root', type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument('--source-root', type=Path, default=DEFAULT_SOURCE)
    parser.add_argument('--destination', type=Path,
                        help='default: SOURCE_ROOT/' + str(DESTINATION))
    parser.add_argument('--check-only', action='store_true',
                        help='require final files and inventory only; no writes or audit verdict')
    args = parser.parse_args()
    cache, source = args.cache_root.resolve(), args.source_root.resolve()
    destination = args.destination.resolve() if args.destination else source / DESTINATION
    try:
        if args.check_only:
            files, excluded = preflight(cache, source)
            print('Presence/inventory check only: ' + str(len(files)) + ' inputs, ' +
                  str(len(excluded)) + ' excluded perf recordings. No archive or qualification created.')
        else:
            archive(cache, source, destination)
    except (ValueError, OSError, KeyError, TypeError, AssertionError, EOFError,
            subprocess.CalledProcessError) as error:
        print('ARCHIVE NONPASS: ' + str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
