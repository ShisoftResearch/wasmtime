#!/usr/bin/env python3
"""Nine-profile final matrix derived from /tmp/parallel-gc-opt-final-matrix.py."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib
from runner_metadata import host_metadata, source_hashes

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
TARGET = Path('/home/shisoft/.cache/wasmtime-other-component-modules/target')
DEFAULTS = tomllib.loads((ROOT / 'crates/wasmtime/Cargo.toml').read_text())['features']['default']
PARALLEL_ONLY = [feature for feature in DEFAULTS if feature != 'transaction-gc-retained'] + ['transaction-gc-parallel']
PROFILES = {
    'both-table': ([], ['transaction-gc-parallel']),
    'both-offset': ([], ['transaction-gc-parallel', 'transaction-address-offset']),
    'both-table-mvcc': ([], ['transaction-gc-parallel', 'transaction-mvcc']),
    'both-offset-mvcc': ([], ['transaction-gc-parallel', 'transaction-address-offset', 'transaction-mvcc']),
    'retained-table': ([], []),
    'retained-moving': ([], ['transaction-gc-offset-moving']),
    'retained-moving-mvcc': ([], ['transaction-gc-offset-moving', 'transaction-mvcc']),
    'parallel-only-table': (['--no-default-features'], PARALLEL_ONLY),
    'parallel-only-offset': (['--no-default-features'], PARALLEL_ONLY + ['transaction-address-offset']),
}
# Union of the previous matrix and /tmp/gc-pause-core-qualify.py, plus the
# retained inventory/source-description checks adjacent to the new factory.
# automatic_gc_ includes pressure_tests; interleaved_gc_ includes root, trace,
# closing preparation and read-only publication-stamp regressions.
FILTERS = [
    'interleaved_gc_', 'parallel_gc_', 'automatic_gc_', 'transaction::components::tests',
    'direct_gc_interleaving', 'moving_offset_gc', 'completed_mark_read_session',
    'pgc_epoch_observation', 'durable_gc_public_prepublication_capture_restarts_after_reopen',
    'durable_gc_public_repeated_process_exit', 'direct_gc::tests', 'gc_small_copy_batch',
    'small_control_capture', 'retained_f_capture', 'raw_copy_large_window',
    'raw_copy_reservation_dax', 'control_verified_',
    'retained_fresh_factory', 'retained_store_', 'retained_cut_', 'retained_carried_',
    'retained_inventory_', 'retained_source_description_', 'trace_admission',
    'closing_preparation', 'volatile_gc_', 'bounded_heap_', 'volatile_arena_heap_', 'transaction_gc_',
]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('profiles', nargs='*', help='default: all nine profiles, sequentially')
    parser.add_argument('--prefix', default='final-qualification')
    parser.add_argument('--target-dir', type=Path, default=TARGET)
    parser.add_argument('--dry-run', action='store_true', help='print commands without running tools or writing results')
    args = parser.parse_args()
    names = args.profiles or list(PROFILES)
    if set(names) - PROFILES.keys():
        parser.error(f'unknown profiles: {sorted(set(names) - PROFILES.keys())}')
    if Path(args.prefix).name != args.prefix or args.prefix in ('.', '..'):
        parser.error('--prefix must be a filename prefix')
    target = args.target_dir.expanduser().resolve()
    commands = {}
    for name in names:
        options, features = PROFILES[name]
        command = ['cargo', 'test', '--offline', '--locked', '-j4', '--target-dir', str(target),
                   '-p', 'wasmtime', *options]
        if features:
            command += ['--features', ','.join(features)]
        commands[name] = command + ['--lib', '--', '--test-threads=4', *FILTERS]
    if args.dry_run:
        print(json.dumps({'cwd': str(ROOT), 'commands': commands}, indent=2))
        return
    log_dir = HERE / f'{args.prefix}-logs'
    log_dir.mkdir(exist_ok=True)
    target.parent.mkdir(parents=True, exist_ok=True)
    manifest = {
        'runner': str(Path(__file__).resolve()),
        'runner_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        'metadata_helper_sha256': hashlib.sha256((HERE / 'runner_metadata.py').read_bytes()).hexdigest(),
        'head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip(),
        'dirty_status': subprocess.check_output(['git', 'status', '--short'], cwd=ROOT, text=True),
        'rustc': subprocess.check_output(['rustc', '--version'], cwd=ROOT, text=True).strip(),
        'cwd': str(ROOT), 'target': str(target), 'filters': FILTERS,
        'scope': 'filtered library qualification; ignored benchmarks not executed', 'cases': [],
    }
    failures = []
    with tempfile.TemporaryDirectory(prefix='gc-pause-final-matrix-', dir=target.parent) as temporary:
        manifest['TMPDIR'] = temporary
        manifest['source_sha256'] = source_hashes(ROOT)
        manifest.update(host_metadata(ROOT, target, log_dir, temporary))
        (HERE / f'{args.prefix}-manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
        for name, command in commands.items():
            log = log_dir / f'{name}.log'
            sources_before = source_hashes(ROOT)
            print(f'{name} running: {log}', flush=True)
            with log.open('w') as output:
                result = subprocess.run(command, cwd=ROOT, stdout=output, stderr=subprocess.STDOUT,
                                        env=dict(os.environ, TMPDIR=temporary))
            text = log.read_text()
            summaries = re.findall(r'^test result: .*|^error.*|^test .*FAILED$', text, re.M)
            counts = re.search(r'test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;', text)
            case = {'profile': name, 'command': command, 'log': str(log), 'returncode': result.returncode,
                    'log_sha256': hashlib.sha256(log.read_bytes()).hexdigest(), 'summaries': summaries,
                    'source_sha256': sources_before, 'source_sha256_after': source_hashes(ROOT)}
            case['source_unchanged'] = case['source_sha256_after'] == sources_before == manifest['source_sha256']
            if counts:
                case.update(zip(('passed', 'failed', 'ignored'), map(int, counts.groups())))
            if result.returncode or not counts or int(counts.group(1)) == 0 or not case['source_unchanged']:
                failures.append(name)
            if not case['source_unchanged']:
                case['validation_error'] = 'source inputs changed during this qualification matrix'
            manifest['cases'].append(case)
            (HERE / f'{args.prefix}-manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
            print(f'{name}: ' + ' | '.join(summaries[-8:]), flush=True)
    if failures:
        raise SystemExit(f'Failed profiles: {failures}')


if __name__ == '__main__':
    main()
