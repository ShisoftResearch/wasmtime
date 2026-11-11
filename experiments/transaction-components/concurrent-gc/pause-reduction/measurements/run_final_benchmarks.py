#!/usr/bin/env python3
"""Final schema-2 runner derived from /tmp/gc-pause-audit-run.py; no source edits."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
from runner_metadata import host_metadata, source_hashes

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
TARGET = Path('/home/shisoft/.cache/wasmtime-other-component-modules/target')
PROFILES = {
    'table': 'transaction-gc-parallel',
    'offset': 'transaction-gc-parallel,transaction-address-offset',
    'table-mvcc': 'transaction-gc-parallel,transaction-mvcc',
    'offset-mvcc': 'transaction-gc-parallel,transaction-address-offset,transaction-mvcc',
    'moving': 'transaction-gc-offset-moving',
    'moving-mvcc': 'transaction-gc-offset-moving,transaction-mvcc',
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('profiles', nargs='*', help='default: all six profiles, sequentially')
    parser.add_argument('--prefix', default='final-schema2')
    parser.add_argument('--target-dir', type=Path, default=TARGET)
    parser.add_argument('--dry-run', action='store_true', help='print commands without running tools or writing results')
    args = parser.parse_args()
    names = args.profiles or list(PROFILES)
    if set(names) - PROFILES.keys():
        parser.error(f'unknown profiles: {sorted(set(names) - PROFILES.keys())}')
    if Path(args.prefix).name != args.prefix or args.prefix in ('.', '..'):
        parser.error('--prefix must be a filename prefix')
    target = args.target_dir.expanduser().resolve()
    commands = {
        name: ['cargo', 'test', '--offline', '--locked', '-j4', '--target-dir', str(target),
               '-p', 'wasmtime', '--features', PROFILES[name], '--lib', '--',
               '--test-threads=1', '--ignored', '--nocapture', 'gc_pause_audit']
        for name in names
    }
    if args.dry_run:
        print(json.dumps({'cwd': str(ROOT), 'commands': commands}, indent=2))
        return
    log_dir = HERE / f'{args.prefix}-logs'
    log_dir.mkdir(exist_ok=True)
    target.parent.mkdir(parents=True, exist_ok=True)
    source = ROOT / 'crates/wasmtime/src/runtime/transaction/durable_gc_integration_tests/interleaved/baseline/pause_audit.rs'
    manifest = {
        'runner': str(Path(__file__).resolve()),
        'runner_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        'metadata_helper_sha256': hashlib.sha256((HERE / 'runner_metadata.py').read_bytes()).hexdigest(),
        'benchmark_sha256': hashlib.sha256(source.read_bytes()).hexdigest(),
        'head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip(),
        'dirty_status': subprocess.check_output(['git', 'status', '--short'], cwd=ROOT, text=True),
        'rustc': subprocess.check_output(['rustc', '--version'], cwd=ROOT, text=True).strip(),
        'cwd': str(ROOT), 'stage': args.prefix, 'target': str(target),
        'scope': 'fresh executions; schema 2 required; no source override or log-cache reuse',
        'cases': [],
    }
    manifest_path = HERE / f'{args.prefix}-manifest.json'
    with tempfile.TemporaryDirectory(prefix=f'gc-pause-{args.prefix}-', dir=target.parent) as temporary:
        manifest['TMPDIR'] = temporary
        manifest['source_sha256'] = source_hashes(ROOT)
        manifest.update(host_metadata(ROOT, target, log_dir, temporary))
        manifest_path.write_text(json.dumps(manifest, indent=2) + '\n')
        for name, command in commands.items():
            log = log_dir / f'{name}.log'
            sources_before = source_hashes(ROOT)
            print(f'{args.prefix} {name} running: {log}', flush=True)
            with log.open('w') as output:
                result = subprocess.run(command, cwd=ROOT, stdout=output, stderr=subprocess.STDOUT,
                                        env=dict(os.environ, TMPDIR=temporary))
            case = {'profile': name, 'command': command, 'log': str(log), 'returncode': result.returncode,
                    'log_sha256': hashlib.sha256(log.read_bytes()).hexdigest(),
                    'source_sha256': sources_before, 'source_sha256_after': source_hashes(ROOT)}
            case['source_unchanged'] = case['source_sha256_after'] == sources_before == manifest['source_sha256']
            manifest['cases'].append(case)
            try:
                if result.returncode:
                    raise RuntimeError(f'Cargo exited {result.returncode}; see {log}')
                if not case['source_unchanged']:
                    raise RuntimeError('source inputs changed during this benchmark matrix')
                rows = []
                for line in log.read_text().splitlines():
                    if 'gc_pause_audit {' in line:
                        rows.append(json.loads('{' + line.split('gc_pause_audit {', 1)[1]))
                collectors = ['RetainedGraph'] if name.startswith('moving') else ['RetainedGraph', 'ParallelSnapshot']
                expected = {(workload, collector, trial) for workload in ('control', 'root_slots', 'reachable_records')
                            for collector in collectors for trial in (1, 2, 3)}
                observed = [(row['workload'], row['collector'], row['trial']) for row in rows]
                if len(observed) != len(expected) or set(observed) != expected:
                    raise RuntimeError(f'incomplete or duplicate trial matrix: {len(rows)} rows')
                for row in rows:
                    if row.get('schema_version') != 2:
                        raise RuntimeError('expected schema_version=2')
                    for key in ('max_public_call_nanos', 'closed_admission_windows',
                                'closing_span_including_open_admissions_nanos'):
                        if key not in row:
                            raise RuntimeError(f'missing schema-2 field: {key}')
                    for stage in row['by_entry_phase'].values():
                        if stage['open_admission_returns'] + stage['closed_admission_returns'] != stage['calls']:
                            raise RuntimeError('inconsistent stage admission counts')
                destination = HERE / f'{args.prefix}-{name}.json'
                destination.write_text(json.dumps(rows, indent=2) + '\n')
                case.update(trials=len(rows), result=str(destination),
                            result_sha256=hashlib.sha256(destination.read_bytes()).hexdigest())
                print(f'{name}: {len(rows)} schema-2 trials', flush=True)
            except Exception as error:
                case['validation_error'] = str(error)
                raise
            finally:
                manifest_path.write_text(json.dumps(manifest, indent=2) + '\n')


if __name__ == '__main__':
    main()
