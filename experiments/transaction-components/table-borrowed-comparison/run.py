#!/usr/bin/env python3
"""Build and run a matched native comparison after model and native gates pass.

The guest/driver is offset-chain-comparison in each checkout. This script never
copies inputs into a checkout or uses a shared Cargo target directory.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import shutil
import statistics
import subprocess
import time

DRIVER = Path('experiments/transaction-components/offset-chain-comparison')
BASE = '71e68482ebf84dc7ee2631ebf7ae90e59a0b024a'
VARIANTS = ('final-offset', 'baseline-table', 'optimized-table')
WORKLOADS = ((1, 0), (1, 1), (1, 64), (128, 0), (128, 1),
             (128, 8), (128, 64), (1024, 0), (1024, 8))
GUARDED = ('crates', 'cranelift', 'winch', 'pulley', 'src', 'sys',
           'sysroot', 'proto', 'prototype', 'prototypes',
           'tests/transaction_gc_tla', '.cargo', 'rust-toolchain',
           'rust-toolchain.toml', 'Cargo.toml', 'Cargo.lock', 'build.rs')
QUALIFIED_PATHS = ('crates', 'tests', 'src', 'Cargo.toml', 'Cargo.lock', 'build.rs')


def require(value, message):
    if not value:
        raise ValueError(message)


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + '\n')


def git(root, *args):
    return subprocess.check_output(['git', *args], cwd=root, text=True).strip()


def source(root, expected=None):
    revision = git(root, 'rev-parse', 'HEAD')
    require(expected is None or revision == expected, f'wrong revision: {root}: {revision}')
    dirty = git(root, 'status', '--porcelain', '--', *GUARDED, str(DRIVER))
    require(not dirty, f'dirty source/driver: {root}: {dirty[:300]}')
    return {'root': str(root), 'revision': revision}


def qualified_inventory(root):
    # Match offset-chain-comparison/qualify.py byte for byte, including
    # non-ignored untracked files. Keep only a digest in this tool's receipt.
    names = git(root, 'ls-files', '-co', '--exclude-standard', '--', *QUALIFIED_PATHS).splitlines()
    return {name: sha(root / name) for name in sorted(set(names))
            if (root / name).is_file()}


def inventory_digest(inventory):
    return hashlib.sha256(json.dumps(inventory, sort_keys=True,
                                     separators=(',', ':')).encode()).hexdigest()


def parser_identity(root):
    # Dropbox creates this operational marker in the shared parser checkout.
    # It is not a parser input; retain its hash separately and reject every
    # other tracked or untracked change rather than alter the user's checkout.
    dirty = git(root, 'status', '--porcelain', '--untracked-files=all').splitlines()
    require(not [line for line in dirty if line != '?? .dropboxignore'],
            'parser checkout has source changes')
    names = git(root, 'ls-files').splitlines()
    inventory = {name: sha(root / name) for name in names if (root / name).is_file()}
    return {'root': str(root), 'revision': git(root, 'rev-parse', 'HEAD'),
            'tracked_files': len(inventory), 'tree_sha256': inventory_digest(inventory),
            'non_source_metadata': {'.dropboxignore': sha(root / '.dropboxignore')}
                if '?? .dropboxignore' in dirty else {}}


def driver_inputs(root):
    base = root / DRIVER
    names = ('Cargo.toml', 'Cargo.lock', 'build.rs')
    files = [base / name for name in names if (base / name).is_file()]
    for directory in ('src', 'fixtures'):
        files += sorted(path for path in (base / directory).rglob('*') if path.is_file())
    require(files and (base / 'Cargo.lock').is_file(), f'missing driver or lock: {base}')
    require(all(not path.is_symlink() for path in files), 'symlinked driver input')
    return {str(path.relative_to(base)): sha(path) for path in files}


def install_control_lock(control, candidate):
    source_lock = candidate / DRIVER / 'Cargo.lock'
    control_lock = control / DRIVER / 'Cargo.lock'
    require(source_lock.is_file() and not source_lock.is_symlink(),
            'candidate driver lockfile is missing or symlinked')
    if not control_lock.exists():
        require(not control_lock.is_symlink(), 'control lockfile is a symlink')
        shutil.copyfile(source_lock, control_lock)
    require(control_lock.is_file() and not control_lock.is_symlink()
            and sha(control_lock) == sha(source_lock),
            'control driver lockfile differs')


def compiler(root):
    rustc = os.environ.get('RUSTC', 'rustc')
    return {'rustc': subprocess.check_output([rustc, '-Vv'], cwd=root, text=True),
            'sysroot': subprocess.check_output([rustc, '--print', 'sysroot'], cwd=root, text=True).strip(),
            'cargo': subprocess.check_output(['cargo', '-V'], cwd=root, text=True).strip()}


def build_environment():
    names = {'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'RUSTC', 'RUSTC_WRAPPER',
             'RUSTC_WORKSPACE_WRAPPER', 'RUSTUP_TOOLCHAIN', 'CARGO_BUILD_TARGET'}
    names.update(name for name in os.environ if name.startswith('CARGO_PROFILE_RELEASE_')
                 or (name.startswith('CARGO_TARGET_') and name.endswith('_RUSTFLAGS')))
    return {name: os.environ.get(name) for name in sorted(names)}


def gate(path, candidate):
    data = json.loads(path.read_text())
    require(data.get('passed') is True and data.get('source_commit') == candidate['revision'],
            'qualification must pass on the exact candidate commit')
    inventory = qualified_inventory(Path(candidate['root']))
    require(data.get('source_sha256') == inventory,
            'qualification inventory differs from candidate source')
    cases = {item['case']: item for item in data['cases']}
    for name in ('library-table-single', 'library-table-mvcc'):
        item = cases.get(name)
        require(item and item['exit_code'] == 0 and item['source_stable']
                and item['summaries_complete'] and item['native_tests_exercised']
                and all(row['status'] == 'ok' and row['failed'] == 0 for row in item['results']),
                f'missing or failed qualification: {name}')
    return {'receipt_sha256': sha(path), 'inventory_sha256': inventory_digest(inventory),
            'inventory_files': len(inventory)}


def build(args):
    control, candidate = args.control.resolve(), args.candidate.resolve()
    require(control != candidate, 'control and candidate checkouts coincide')
    sources = {'control': source(control, BASE), 'candidate': source(candidate)}
    qualification = gate(args.qualification.resolve(), sources['candidate'])
    install_control_lock(control, candidate)
    inputs = driver_inputs(control)
    require(inputs == driver_inputs(candidate), 'driver inputs differ')
    require(compiler(control) == compiler(candidate), 'compiler or sysroot differs')
    environment = build_environment()
    parser_root = args.parser_root.resolve() if args.parser_root else candidate.parent / 'wasm-tools-transaction'
    parser_before = parser_identity(parser_root)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    reuse = json.loads(args.reuse_build.read_text()) if args.reuse_build else None
    if reuse:
        require(reuse['sources']['control'] == sources['control']
                and reuse['driver_inputs'] == inputs
                and reuse['compiler'] == compiler(control)
                and reuse['parser'] == parser_before
                and reuse['build_environment'] == environment,
                'cannot reuse a target with different control inputs or toolchain')
        target = Path(reuse['target_dir']).resolve()
        require(target.is_dir() and not Path(reuse['target_dir']).is_symlink(),
                'previous dedicated target is unavailable')
        require(args.target_dir is None or args.target_dir.resolve() == target,
                'target override disagrees with previous build')
    else:
        target = args.target_dir.resolve() if args.target_dir else output / 'target'
        require(not target.exists(), 'use a fresh dedicated target directory')
    bins = output / 'bin'
    bins.mkdir()
    artifacts = []
    for label in VARIANTS:
        root = candidate if label == 'optimized-table' else control
        feature = 'offset' if label == 'final-offset' else 'table'
        for visibility in ('single', 'mvcc'):
            case = f'{label}-{visibility}'
            command = ['cargo', 'build', '--release', '--offline', '--locked',
                       '--no-default-features', '--manifest-path', str(root / DRIVER / 'Cargo.toml'),
                       '--target-dir', str(target), '--features',
                       ','.join([feature] + (['mvcc'] if visibility == 'mvcc' else []))]
            env = dict(os.environ, CARGO_BUILD_JOBS=str(args.jobs), CARGO_INCREMENTAL='0',
                       CARGO_PROFILE_RELEASE_DEBUG='0')
            with (output / f'{case}.log').open('wb') as stream:
                run = subprocess.run(command, cwd=root, env=env, stdout=stream,
                                     stderr=subprocess.STDOUT)
            require(run.returncode == 0, f'build failed: {case}')
            binary = bins / case
            shutil.copy2(target / 'release' / 'wasmtime-offset-chain-comparison', binary)
            artifacts.append({'label': label, 'visibility': visibility, 'binary': str(binary),
                              'sha256': sha(binary), 'command': command,
                              'log_sha256': sha(output / f'{case}.log')})
            require(source(root) == sources['candidate' if root == candidate else 'control'],
                    'source changed during build')
            require(driver_inputs(control) == inputs == driver_inputs(candidate),
                    'driver changed during build')
            require(compiler(control) == compiler(candidate), 'compiler changed during build')
            require(build_environment() == environment, 'build environment changed')
            require(parser_identity(parser_root) == parser_before, 'parser changed during build')
            gate(args.qualification.resolve(), sources['candidate'])
    save(output / 'build.json', {'sources': sources, 'driver_inputs': inputs,
                                'compiler': compiler(control), 'parser': parser_before,
                                'build_environment': environment,
                                'qualification': qualification,
                                'qualification_path': str(args.qualification.resolve()),
                                'target_dir': str(target),
                                'reused_build_sha256': sha(args.reuse_build) if reuse else None,
                                'builder_sha256': sha(Path(__file__)), 'artifacts': artifacts})


def validate(raw, case, *, reads, repeats, data_dir):
    label, visibility, parents, updates, trial = case
    require(raw.get('schema') == 'offset-chain-comparison-v1' and raw.get('ok') is True,
            'native oracle failed')
    require(raw['build']['addressing'] == ('offset' if label == 'final-offset' else 'table')
            and raw['build']['mvcc'] == (visibility == 'mvcc')
            and raw['build']['debug_assertions'] is False, 'wrong binary')
    components = raw['build']['compiled_components']
    require('visibility: ' + ('Mvcc' if visibility == 'mvcc' else 'SingleVersion') in components
            and 'addressing: ' + ('PersistentOffset' if label == 'final-offset' else 'ObjectTable') in components
            and 'concurrency_control: LockBased' in components,
            'wrong compiled runtime components')
    expected_args = {'label': label, 'parents': parents, 'updates': updates,
                     'trial': trial, 'reads': reads, 'repeat_reads': repeats,
                     'data_dir': str(data_dir), 'padding_fields': 1,
                     'log_blocks': 512, 'phase': 'all'}
    require(all(raw['args'].get(key) == value for key, value in expected_args.items()),
            'wrong workload')
    expected = 7 + updates
    require(raw['fixture']['expected_final_value'] == expected
            and raw['fixture']['parents'] == parents
            and raw['fixture']['padding_fields'] == 1
            and raw['fixture']['live_objects'] == parents + 2,
            'fixture oracle failed')
    writes = raw['writes']['native_calls']
    require(raw['writes']['commits'] == writes['count'] == updates
            and len(writes['latency_ns']) == updates, 'missing commits or update samples')
    require(raw['fixture']['read_case'] == ('seeded-single-version' if updates == 0 else 'post-update-alias'),
            'wrong read classification')
    if updates == 0:
        require(writes['total_ns'] == 0 and writes['latency_ns'] == []
                and all(writes[key] is None for key in ('p50_ns', 'p95_ns', 'max_ns'))
                and raw['storage']['update_logical_growth_bytes'] == 0,
                'zero-update control performed work')
    stages = {'initialized', 'after_updates_and_reads', 'reopened_before_gc',
              'after_gc', 'reopened_after_gc'}
    require({row['stage'] for row in raw['validation']} == stages
            and all(row['ok'] and row['distinct_parents'] and row['all_fields_checked']
                    and row['live_objects'] == parents + 2 for row in raw['validation']),
            'graph/recovery oracle failed')
    require(raw['gc']['complete'] is True and raw['gc']['transactions_allowed'] is True,
            'GC oracle failed')
    for name in ('pre_gc_reopen', 'post_gc_reopen'):
        opening = raw['setup'][name]
        require(opening['reuse_compiled_engine_module'] is True
                and opening['os_cache_evicted'] is False,
                f'{name} recovery setup changed')
    require(raw['automatic_gc_final']['enabled'] is False
            and raw['automatic_gc_final']['completed_cycles'] == 0,
            'automatic GC contaminated measurement')
    require(raw['reads']['first_alias']['checksum'] == expected
            and raw['reads']['old_host_alias']['identity_and_child_alias_ok'] is True,
            'read/alias oracle failed')
    for stage in ('reads', 'reopened_reads'):
        require(raw[stage]['alias_per_transaction']['count'] == reads
                and raw[stage]['child_per_transaction']['count'] == reads,
                f'{stage} read transaction count differs')
        require(raw[stage]['first_alias']['checksum'] == expected,
                f'{stage} first alias checksum failed')
        repeat = raw[stage]['repeat_in_one_transaction']
        checksum = repeats * expected + repeats * (repeats - 1) // 2
        require(repeat['child_precast']['checksum'] == checksum
                and repeat['alias']['checksum'] == checksum
                and repeat['child']['checksum'] == checksum
                and repeat['expected_checksum'] == checksum
                and repeat['iterations_per_transaction'] == repeats,
                f'{stage} repeated-read oracle failed')
        require(raw[stage]['zero_history_repeat_child'] == (repeat['child'] if updates == 0 else None),
                f'{stage} zero-history control differs')


def measure(args):
    build_path = args.build.resolve()
    built = json.loads(build_path.read_text())
    require(source(Path(built['sources']['control']['root']), BASE) == built['sources']['control'],
            'control changed')
    require(source(Path(built['sources']['candidate']['root'])) == built['sources']['candidate'],
            'candidate changed')
    require(driver_inputs(Path(built['sources']['control']['root'])) == built['driver_inputs']
            == driver_inputs(Path(built['sources']['candidate']['root'])), 'driver changed')
    require(compiler(Path(built['sources']['control']['root'])) == built['compiler']
            == compiler(Path(built['sources']['candidate']['root'])), 'compiler changed')
    require(parser_identity(Path(built['parser']['root'])) == built['parser'], 'parser changed')
    require(build_environment() == built['build_environment'], 'build environment changed')
    require(gate(Path(built['qualification_path']), built['sources']['candidate'])
            == built['qualification'], 'qualification changed')
    require(sha(Path(__file__)) == built['builder_sha256'], 'orchestrator changed after build')
    artifacts = {(a['label'], a['visibility']): a for a in built['artifacts']}
    require(len(artifacts) == 6 and all(sha(a['binary']) == a['sha256'] for a in artifacts.values()),
            'binary changed or missing')
    require(args.cpu in os.sched_getaffinity(0), 'CPU unavailable')
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    groups = [(visibility, p, u) for visibility in ('single', 'mvcc') for p, u in WORKLOADS]
    random.Random(20261112).shuffle(groups)
    plan = []
    for trial in range(1, args.repetitions + 1):
        for index, (visibility, parents, updates) in enumerate(groups):
            shift = (trial + index) % 3
            order = VARIANTS[shift:] + VARIANTS[:shift]
            if trial > args.repetitions // 2:
                order = tuple(reversed(order))
            plan += [(label, visibility, parents, updates, trial) for label in order]
    save(output / 'plan.json', {'cases': plan, 'cpu': args.cpu, 'reads': args.reads,
                                'repeat_reads': args.repeat_reads, 'seed': 20261112})
    save(output / 'host.json', {'platform': platform.platform(),
                                'affinity': sorted(os.sched_getaffinity(0)),
                                'build_sha256': sha(build_path), 'load': Path('/proc/loadavg').read_text()})
    for label, visibility, parents, updates, trial in plan:
        name = f'{visibility}-p{parents}-u{updates}-r{trial}-{label}'
        folder = output / 'cases' / name
        folder.mkdir(parents=True)
        artifact = artifacts[label, visibility]
        command = ['taskset', '-c', str(args.cpu), artifact['binary'],
                   '--data-dir', str(output / 'stores' / name), '--parents', str(parents),
                   '--updates', str(updates), '--reads', str(args.reads),
                   '--repeat-reads', str(args.repeat_reads), '--padding-fields', '1',
                   '--log-blocks', '512', '--phase', 'all', '--label', label,
                   '--trial', str(trial)]
        start = time.monotonic()
        with (folder / 'stdout.json').open('wb') as stdout, (folder / 'stderr.log').open('wb') as stderr:
            run = subprocess.run(command, stdout=stdout, stderr=stderr, timeout=600)
        receipt = {'command': command, 'exit_code': run.returncode,
                   'seconds': time.monotonic() - start,
                   'binary_sha256': artifact['sha256'],
                   'stdout_sha256': sha(folder / 'stdout.json'),
                   'stderr_sha256': sha(folder / 'stderr.log')}
        save(folder / 'receipt.json', receipt)
        require(run.returncode == 0, f'native process failed: {name}')
        validate(json.loads((folder / 'stdout.json').read_text()),
                 (label, visibility, parents, updates, trial), reads=args.reads,
                 repeats=args.repeat_reads, data_dir=output / 'stores' / name)
        receipt['passed'] = True
        save(folder / 'receipt.json', receipt)
        print(name, flush=True)
    save(output / 'completion.json', {'passed': True, 'cases': len(plan),
                                      'build_sha256': sha(build_path),
                                      'plan_sha256': sha(output / 'plan.json')})


def analyze(args):
    campaign = args.campaign.resolve()
    completion = json.loads((campaign / 'completion.json').read_text())
    require(completion['passed'] is True, 'campaign incomplete')
    plan_data = json.loads((campaign / 'plan.json').read_text())
    require(sha(campaign / 'plan.json') == completion['plan_sha256'], 'plan changed')
    plan = plan_data['cases']
    groups = {}
    for label, visibility, parents, updates, trial in plan:
        name = f'{visibility}-p{parents}-u{updates}-r{trial}-{label}'
        folder = campaign / 'cases' / name
        receipt = json.loads((folder / 'receipt.json').read_text())
        require(receipt.get('passed') is True and receipt['exit_code'] == 0
                and receipt['stdout_sha256'] == sha(folder / 'stdout.json'),
                f'unvalidated case: {name}')
        raw = json.loads((folder / 'stdout.json').read_text())
        validate(raw, (label, visibility, parents, updates, trial),
                 reads=plan_data['reads'], repeats=plan_data['repeat_reads'],
                 data_dir=campaign / 'stores' / name)
        groups.setdefault((visibility, parents, updates, trial), {})[label] = raw
    metrics = {
        'warm_precast_scalar_batch': ('warm', 'whole guest batch including one cast and transaction',
            lambda d: d['reads']['repeat_in_one_transaction']['child_precast']['duration_ns']),
        'warm_alias_batch': ('warm', 'whole guest batch including transaction',
            lambda d: d['reads']['repeat_in_one_transaction']['alias']['duration_ns']),
        'first_post_update_alias': ('cold', 'first post-update alias guest call, or seed control',
            lambda d: d['reads']['first_alias']['duration_ns']),
        'committed_updates_native_total': ('updates', 'sum of native typed-call latencies',
            lambda d: d['writes']['native_calls']['total_ns']),
        'pre_gc_recovery_open_total': ('recovery', 'fresh Store open and instantiate after first close; OS cache not evicted',
            lambda d: d['setup']['pre_gc_reopen']['store_open_total_ns']),
        'post_gc_recovery_open_total': ('recovery', 'fresh Store open and instantiate after GC; OS cache not evicted',
            lambda d: d['setup']['post_gc_reopen']['store_open_total_ns']),
        'reopened_warm_precast_scalar_batch': ('recovery_read', 'post-reopen whole guest batch including one cast and transaction',
            lambda d: d['reopened_reads']['repeat_in_one_transaction']['child_precast']['duration_ns']),
        'gc_native_total': ('gc', 'sum of native GC call latencies; quiescent explicit GC',
            lambda d: d['gc']['native_calls']['total_ns']),
    }
    comparisons = (('optimized-table', 'baseline-table'),
                   ('optimized-table', 'final-offset'),
                   ('baseline-table', 'final-offset'))
    observations = {}
    for (visibility, parents, updates, trial), values in groups.items():
        require(set(values) == set(VARIANTS), 'unmatched trial')
        require(len({(v['fixture']['wat_fnv1a64'], v['fixture']['wat_bytes'])
                     for v in values.values()}) == 1, 'guest WAT differs within matched trial')
        for numerator, denominator in comparisons:
            for metric, (cohort, scope, extract) in metrics.items():
                if metric == 'committed_updates_native_total' and updates == 0:
                    continue
                a, b = extract(values[numerator]), extract(values[denominator])
                require(b > 0, f'zero denominator: {metric}')
                key = (visibility, parents, updates, cohort, metric, scope,
                       numerator, denominator)
                observations.setdefault(key, []).append({'trial': trial, 'ratio': a / b,
                                                           'numerator_ns': a, 'denominator_ns': b})
    rows = []
    for key, values in sorted(observations.items()):
        ratios = [v['ratio'] for v in values]
        rows.append(dict(zip(('visibility', 'parents', 'updates', 'cohort',
                              'metric', 'scope', 'numerator', 'denominator'), key),
                         trials=values, median_ratio=statistics.median(ratios),
                         min_ratio=min(ratios), max_ratio=max(ratios),
                         median_numerator_ns=statistics.median(v['numerator_ns'] for v in values),
                         median_denominator_ns=statistics.median(v['denominator_ns'] for v in values)))
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    save(output / 'pairs.json', {'schema': 'table-borrowed-matched-pairs-v1',
                                 'campaign_sha256': sha(campaign / 'completion.json'),
                                 'semantics': 'matched within-trial whole-operation duration ratios; min/max are observed spreads, not confidence intervals; no row is a raw field-load timing',
                                 'rows': rows})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('build', 'measure', 'analyze'))
    parser.add_argument('--control', type=Path)
    parser.add_argument('--candidate', type=Path)
    parser.add_argument('--qualification', type=Path)
    parser.add_argument('--parser-root', type=Path)
    parser.add_argument('--target-dir', type=Path)
    parser.add_argument('--reuse-build', type=Path,
                        help='reuse a prior dedicated Cargo cache after verifying common inputs; rebuild and hash every variant')
    parser.add_argument('--build', type=Path)
    parser.add_argument('--campaign', type=Path)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cpu', type=int, default=14)
    parser.add_argument('--jobs', type=int, default=4)
    parser.add_argument('--reads', type=int, default=100)
    parser.add_argument('--repeat-reads', type=int, default=5000)
    parser.add_argument('--repetitions', type=int, default=6)
    args = parser.parse_args()
    if args.action == 'build':
        require(args.control and args.candidate and args.qualification,
                'build requires --control, --candidate, and --qualification')
        build(args)
    elif args.action == 'measure':
        require(args.build, 'measure requires --build')
        measure(args)
    else:
        require(args.campaign, 'analyze requires --campaign')
        analyze(args)


if __name__ == '__main__':
    main()
