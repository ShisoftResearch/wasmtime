#!/usr/bin/env python3
"""Compare baseline/optimized offset reads and object tables with one native harness."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import shutil
import subprocess
import time
import tomllib

HERE = Path(__file__).resolve().parent
DEFAULT_REFERENCE = HERE.parents[2].parent / 'offset-mutator-fastpath-control-2026-11-12'
DEFAULT_CANDIDATE = HERE.parents[2]
VARIANTS = ('baseline-offset', 'optimized-offset', 'object-table')
RELATIVE = Path('experiments/transaction-components/offset-chain-comparison')
GUARDED = ['crates', 'cranelift', 'winch', 'pulley', 'src', 'sys', 'sysroot', 'proto', 'prototype', 'prototypes',
           'tests/transaction_gc_tla', '.cargo', 'rust-toolchain', 'rust-toolchain.toml',
           'Cargo.toml', 'Cargo.lock', 'build.rs']


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(path):
    h = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def save(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + '.tmp')
    temporary.write_text(json.dumps(value, indent=2, sort_keys=True) + '\n')
    temporary.replace(path)


def capture(command, cwd=None):
    return subprocess.check_output(command, cwd=cwd, text=True).strip()


def source_identity(root):
    status = capture(['git', 'status', '--porcelain', '--', *GUARDED], root)
    require(not status, 'runtime source is dirty: ' + str(root) + '\n' + status)
    return dict(root=str(root), revision=capture(['git', 'rev-parse', 'HEAD'], root))


def compiler_identity(root):
    rustc = os.environ.get('RUSTC', 'rustc')
    return dict(rustc=capture([rustc, '-Vv'], root), sysroot=capture([rustc, '--print', 'sysroot'], root),
                cargo=capture(['cargo', '-V'], root))


def wasm_tools_identity(root):
    files = capture(['git', 'ls-files'], root).splitlines()
    inventory = {name: sha(root / name) for name in files if (root / name).is_file()}
    encoded = json.dumps(inventory, sort_keys=True, separators=(',', ':')).encode()
    return dict(root=str(root), revision=capture(['git', 'rev-parse', 'HEAD'], root),
                tracked_files=len(inventory), tree_sha256=hashlib.sha256(encoded).hexdigest())


def execute(command, cwd, log, env=None, timeout=1800):
    started = time.time()
    with log.open('xb') as stream:
        result = subprocess.run(command, cwd=cwd, env=env, stdout=stream,
                                stderr=subprocess.STDOUT, timeout=timeout)
    receipt = dict(command=command, cwd=str(cwd), exit_code=result.returncode,
                   elapsed_seconds=time.time() - started, log_sha256=sha(log))
    save(log.with_suffix('.json'), receipt)
    require(result.returncode == 0, 'command failed; see ' + str(log))
    return receipt


def driver_input_names(driver):
    names = ['Cargo.toml']
    if (driver / 'build.rs').exists():
        names.append('build.rs')
    for directory in ('src', 'fixtures'):
        require((driver / directory).is_dir(), 'missing benchmark input directory: ' + directory)
        require(not (driver / directory).is_symlink(), 'benchmark input directory is a symlink')
        for path in sorted((driver / directory).rglob('*')):
            require(not path.is_symlink(), 'benchmark input is a symlink: ' + str(path))
            if path.is_file():
                names.append(str(path.relative_to(driver)))
    require(all((driver / name).is_file() and not (driver / name).is_symlink() for name in names),
            'benchmark inputs must be regular files')
    return names


def overlay_common_driver(source, target):
    """Replace only benchmark build inputs; keep unrelated package files intact."""
    require(target.resolve() == target.absolute(), 'benchmark overlay path must not traverse symlinks')
    require(source.resolve() != target.resolve(), 'reference and candidate benchmark paths coincide')
    names = driver_input_names(source)
    target.mkdir(parents=True, exist_ok=True)
    # Remove obsolete modules/fixtures too, so Cargo cannot auto-discover an old
    # src/bin target or build.rs. Never remove anything outside this package.
    for name in ('Cargo.toml', 'build.rs', 'src', 'fixtures'):
        path = target / name
        if path.is_symlink() or path.is_file():
            path.unlink()
        elif path.exists():
            shutil.rmtree(path)
    for name in names:
        destination = target / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / name, destination)
    require(driver_input_names(target) == names, 'benchmark overlay input inventory differs')
    return names


def driver_hashes(driver):
    lock = driver / 'Cargo.lock'
    require(lock.is_file() and not lock.is_symlink(), 'benchmark lockfile must be a regular file')
    return {name: sha(driver / name) for name in [*driver_input_names(driver), 'Cargo.lock']}


def build(args):
    output = args.output.resolve()
    require(not output.exists(), 'use a fresh build evidence directory')
    output.mkdir(parents=True)
    shutil.copyfile(Path(__file__), output / 'builder.py')
    roots = dict(reference=args.reference_root.resolve(), candidate=args.candidate_root.resolve())
    require(roots['candidate'] == HERE.parents[2], 'run the builder from the candidate driver checkout')
    sources = {label: source_identity(root) for label, root in roots.items()}
    compilers = {label: compiler_identity(root) for label, root in roots.items()}
    require(compilers['reference'] == compilers['candidate'], 'reference/candidate compilers differ')
    tools = (roots['candidate'].parent / 'wasm-tools-transaction').resolve()
    tools_before = wasm_tools_identity(tools)
    old_driver = roots['reference'] / RELATIVE
    # Only the common driver is overlaid. Neither runtime is edited.
    overlay_common_driver(HERE, old_driver)
    env = dict(os.environ, CARGO_BUILD_JOBS=str(args.jobs), CARGO_INCREMENTAL='0',
               CARGO_PROFILE_RELEASE_DEBUG='0')
    lock_command = ['cargo', 'generate-lockfile', '--offline', '--manifest-path', str(HERE / 'Cargo.toml')]
    execute(lock_command, roots['candidate'], output / 'lock.log', env)
    if (old_driver / 'Cargo.lock').is_symlink():
        (old_driver / 'Cargo.lock').unlink()
    shutil.copyfile(HERE / 'Cargo.lock', old_driver / 'Cargo.lock')
    common = driver_hashes(HERE)
    require(driver_hashes(old_driver) == common, 'driver differs')
    target = args.target_dir.resolve()
    bins = output / 'bin'
    bins.mkdir()
    results = []
    for label in VARIANTS:
        root = roots['reference'] if label == 'baseline-offset' else roots['candidate']
        addressing = 'table' if label == 'object-table' else 'offset'
        for visibility in ('single', 'mvcc'):
            require(compiler_identity(root) == compilers['candidate'], 'compiler changed before build')
            require(driver_hashes(HERE) == driver_hashes(old_driver) == common,
                    'common benchmark inputs changed before build')
            case = label + '-' + visibility
            command = ['cargo', 'build', '--release', '--offline', '--locked', '--no-default-features',
                       '--manifest-path', str(root / RELATIVE / 'Cargo.toml'),
                       '--target-dir', str(target)]
            features = [addressing] + (['mvcc'] if visibility == 'mvcc' else [])
            command += ['--features', ','.join(features)]
            print('building ' + case, flush=True)
            receipt = execute(command, root, output / (case + '.log'), env)
            require(compiler_identity(root) == compilers['candidate'], 'compiler changed during build')
            require(driver_hashes(HERE) == driver_hashes(old_driver) == common,
                    'common benchmark inputs changed during build')
            binary = bins / case
            package = tomllib.loads((HERE / 'Cargo.toml').read_text())['package']['name']
            shutil.copy2(target / 'release' / package, binary)
            results.append(dict(label=label, visibility=visibility, addressing=addressing, binary=str(binary),
                                binary_sha256=sha(binary), build=receipt))
    require({label: source_identity(root) for label, root in roots.items()} == sources, 'source changed during build')
    require(wasm_tools_identity(tools) == tools_before, 'wasm-tools changed during build')
    save(output / 'build.json', dict(schema_version=1, sources=sources, wasm_tools=tools_before,
         builder_sha256=sha(Path(__file__)),
         common_driver_sha256=common, rustc=compilers['candidate']['rustc'],
         cargo=compilers['candidate']['cargo'], compilers=compilers,
         environment={k: env.get(k) for k in sorted(set([
             'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'RUSTC', 'RUSTC_WRAPPER',
             'RUSTC_WORKSPACE_WRAPPER', 'RUSTUP_TOOLCHAIN', 'CARGO_BUILD_TARGET',
             'CARGO_BUILD_JOBS', 'CARGO_INCREMENTAL', 'CARGO_PROFILE_RELEASE_DEBUG',
         ] + [k for k in env if k.startswith('CARGO_PROFILE_RELEASE_')
              or (k.startswith('CARGO_TARGET_') and k.endswith('_RUSTFLAGS'))]))}, artifacts=results))


def parse_workloads(args):
    workloads = ([tuple(map(int, pair.split(':'))) for pair in args.workloads.split(',')]
                 if args.workloads else [(p, u) for p in map(int, args.parents.split(','))
                                        for u in map(int, args.updates.split(','))])
    require(workloads and all(len(pair) == 2 and pair[0] > 0 and pair[1] >= 0 for pair in workloads),
            'workloads require positive parents and nonnegative updates')
    require(len(set(workloads)) == len(workloads), 'duplicate workload')
    return workloads


def run(args):
    output = args.output.resolve()
    require(not output.exists(), 'use a fresh campaign evidence directory')
    output.mkdir(parents=True)
    shutil.copyfile(Path(__file__), output / 'runner.py')
    build_path = args.build.resolve()
    built = json.loads(build_path.read_text())
    artifacts = {(a['label'], a['visibility']): a for a in built['artifacts']}
    for a in artifacts.values():
        require(sha(a['binary']) == a['binary_sha256'], 'benchmark binary changed')
    require(args.cpu in os.sched_getaffinity(0), 'requested CPU is unavailable')
    workloads = parse_workloads(args)
    groups = [(visibility, parents, updates) for visibility in ('single', 'mvcc')
              for parents, updates in workloads]
    random.Random(20261112).shuffle(groups)
    plan = []
    for repetition in range(1, args.repetitions + 1):
        for group_index, (visibility, parents, updates) in enumerate(groups):
            shift = (repetition + group_index) % len(VARIANTS)
            order = VARIANTS[shift:] + VARIANTS[:shift]
            if repetition > 3:
                order = tuple(reversed(order))
            for label in order:
                case = f'{visibility}-p{parents}-u{updates}-r{repetition}-{label}'
                plan.append(dict(id=case, visibility=visibility, parents=parents,
                                 updates=updates, repetition=repetition, label=label))
    save(output / 'plan.json', dict(schema_version=1, cases=plan, reads=args.reads,
          repeat_reads=args.repeat_reads, log_blocks=args.log_blocks, padding_fields=1,
          cpu=args.cpu, repetitions=args.repetitions, seed=20261112,
          scope=args.scope, order='rotating three-variant order, reversed in second three rounds'))
    save(output / 'host.json', dict(platform=platform.platform(), cpuinfo=Path('/proc/cpuinfo').read_text(),
         affinity=sorted(os.sched_getaffinity(0)), load_before=Path('/proc/loadavg').read_text(),
         cpu_stat_before=Path('/proc/stat').read_text(), build_sha256=sha(build_path), build_path=str(build_path),
         runner_sha256=sha(Path(__file__)), rustc=built['rustc'],
         filesystem=capture(['findmnt', '-J', '-T', str(output)])))
    for case in plan:
        folder = output / 'cases' / case['id']
        folder.mkdir(parents=True)
        data = output / 'stores' / case['id']
        data.parent.mkdir(exist_ok=True)
        artifact = artifacts[(case['label'], case['visibility'])]
        command = ['taskset', '-c', str(args.cpu), artifact['binary'],
                   '--data-dir', str(data), '--parents', str(case['parents']),
                   '--updates', str(case['updates']), '--reads', str(args.reads),
                   '--repeat-reads', str(args.repeat_reads), '--padding-fields', '1',
                   '--log-blocks', str(args.log_blocks),
                   '--phase', 'all', '--label', case['label'],
                   '--trial', str(case['repetition'])]
        save(folder / 'started.json', dict(case=case, command=command,
             load_before=Path('/proc/loadavg').read_text(), status='running'))
        started = time.monotonic()
        with (folder / 'stdout.json').open('xb') as out, (folder / 'stderr.log').open('xb') as err:
            result = subprocess.run(command, stdout=out, stderr=err, timeout=600)
        receipt = dict(case=case, command=command, exit_code=result.returncode,
                       process_wall_seconds=time.monotonic() - started,
                       stdout_sha256=sha(folder / 'stdout.json'), stderr_sha256=sha(folder / 'stderr.log'),
                       binary_sha256=artifact['binary_sha256'], load_after=Path('/proc/loadavg').read_text())
        save(folder / 'receipt.json', receipt)
        require(result.returncode == 0, 'native case failed: ' + str(folder))
        raw = json.loads((folder / 'stdout.json').read_text())
        require(isinstance(raw, dict), 'invalid native output')
        validate_native(raw, case, data, args.reads, args.repeat_reads, args.log_blocks)
        save(folder / 'validated.json', dict(status='native-contract-passed', case=case,
             stdout_sha256=receipt['stdout_sha256'], validator_sha256=sha(Path(__file__))))
        print(case['id'] + ' passed', flush=True)
    save(output / 'completion.json', dict(status='all-native-processes-passed', cases=len(plan),
         build_sha256=sha(build_path), plan_sha256=sha(output / 'plan.json'),
         load_after=Path('/proc/loadavg').read_text()))


def validate_native(raw, case, data, reads, repeats, log_blocks=64):
    require(raw.get('schema') == 'offset-chain-comparison-v1' and raw.get('ok') is True,
            'native result schema or correctness failure')
    require(raw['build']['mvcc'] == (case['visibility'] == 'mvcc'), 'wrong visibility binary')
    require(raw['build']['debug_assertions'] is False, 'benchmark is not a release build')
    addressing = 'table' if case['label'] == 'object-table' else 'offset'
    require(raw['build']['addressing'] == addressing, 'wrong addressing binary')
    compiled = raw['build']['compiled_components']
    visibility = 'Mvcc' if case['visibility'] == 'mvcc' else 'SingleVersion'
    mode = 'ObjectTable' if addressing == 'table' else 'PersistentOffset'
    require('visibility: ' + visibility in compiled and 'addressing: ' + mode in compiled
            and 'concurrency_control: LockBased' in compiled, 'wrong runtime components')
    expected_args = dict(parents=case['parents'], updates=case['updates'], reads=reads,
                         repeat_reads=repeats, trial=case['repetition'], phase='all',
                         data_dir=str(data), padding_fields=1, label=case['label'], log_blocks=log_blocks)
    require(all(raw['args'].get(k) == v for k, v in expected_args.items()), 'native workload changed')
    expected_value = 7 + case['updates']
    require(raw['fixture']['expected_final_value'] == expected_value, 'wrong fixture oracle')
    require(raw['writes']['commits'] == raw['writes']['native_calls']['count'] == case['updates'],
            'missing committed updates')
    require(len(raw['writes']['native_calls']['latency_ns']) == case['updates'], 'missing write samples')
    expected_case = 'seeded-single-version' if case['updates'] == 0 else 'post-update-alias'
    require(raw['fixture']['read_case'] == expected_case, 'wrong read-case classification')
    if case['updates'] == 0:
        write = raw['writes']['native_calls']
        require(write['total_ns'] == 0 and write['latency_ns'] == []
                and all(write[k] is None for k in ('p50_ns', 'p95_ns', 'max_ns')),
                'zero-history control performed timed updates or fabricated latency')
        require(raw['storage']['update_logical_growth_bytes'] == 0,
                'zero-history control changed logical storage length during update window')
    for stage in ('reads', 'reopened_reads'):
        expected_control = raw[stage]['repeat_in_one_transaction']['child'] if case['updates'] == 0 else None
        require(raw[stage]['zero_history_repeat_child'] == expected_control,
                'zero-history direct-read metric differs from its actual timed call')
        repeat = raw[stage]['repeat_in_one_transaction']
        expected_sum = repeats * expected_value + repeats * (repeats - 1) // 2
        if repeats:
            require(repeat['child_precast']['checksum'] == expected_sum,
                    'precast scalar-repeat checksum failed')
        else:
            require(repeat['child_precast'] is None, 'unexpected precast repeat call')
    require(raw['reads']['alias_per_transaction']['count'] == reads, 'missing alias read samples')
    require(raw['reads']['child_per_transaction']['count'] == reads, 'missing direct read samples')
    require(raw['reads']['first_alias']['checksum'] == expected_value, 'first alias read failed')
    require(raw['reads']['old_host_alias']['identity_and_child_alias_ok'] is True, 'host alias identity failed')
    stages = {'initialized', 'after_updates_and_reads', 'reopened_before_gc', 'after_gc', 'reopened_after_gc'}
    require({v['stage'] for v in raw['validation']} == stages, 'missing native validation stage')
    require(all(v['ok'] and v['distinct_parents'] and v['all_fields_checked']
                and v['live_objects'] == case['parents'] + 2 for v in raw['validation']),
            'graph oracle failed')
    require(raw['gc']['complete'] is True and raw['gc']['transactions_allowed'] is True,
            'GC did not finish successfully')
    require(raw['automatic_gc_final']['enabled'] is False
            and raw['automatic_gc_final']['completed_cycles'] == 0, 'automatic GC contaminated timings')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['build', 'run'])
    parser.add_argument('--reference-root', type=Path, default=DEFAULT_REFERENCE)
    parser.add_argument('--candidate-root', type=Path, default=DEFAULT_CANDIDATE)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--target-dir', type=Path)
    parser.add_argument('--build', type=Path)
    parser.add_argument('--cpu', type=int, default=14)
    parser.add_argument('--parents', default='1,128,1024')
    parser.add_argument('--updates', default='0,1,8,64')
    parser.add_argument('--workloads', help='explicit parent:updates pairs, replacing the product')
    parser.add_argument('--reads', type=int, default=100)
    parser.add_argument('--repeat-reads', type=int, default=10000)
    parser.add_argument('--log-blocks', type=int, default=512)
    parser.add_argument('--repetitions', type=int, default=6)
    parser.add_argument('--scope', default='measured-local-nvme')
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    if args.action == 'build':
        require(args.target_dir is not None, '--target-dir is required for builds')
        build(args)
    else:
        require(args.build is not None, '--build is required for runs')
        run(args)


if __name__ == '__main__':
    main()
