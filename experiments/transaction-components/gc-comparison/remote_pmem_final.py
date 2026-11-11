#!/usr/bin/env python3
"""Qualify the final frozen cc-lockbased libtest; never build or patch sources.

`plan` is pure Python. `run --execute` is for the operator only after final GC
qualification and all-component build completion, before campaign timings.
"""
import argparse
import ast
from collections import Counter
from contextlib import ExitStack
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time
import traceback

from all_components_build import canonical, digest, outside, save, verify_sources

REGRESSIONS = (
    'runtime::transaction::persist::tests::dax_stress_recovery_selects_all_published_ids_and_validates_samples',
    'runtime::transaction::persist::tests::file_backed_durable_log_selected_objects_validate_retired_chunk_reuse_after_reopen',
)
HARDWARE = (
    'runtime::vm::memory::tmemory::block_region::tests::dax_pmem_mapping_accepts_real_fsdax_path',
    'runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_commit_survives_reopen',
    'runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_growth_survives_reopen',
    'runtime::vm::memory::tmemory::tests::dax_pmem_fsdax_zero_capacity_grows_after_reopen',
    'runtime::transaction::persist::tests::dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen',
)
STRESS = 'runtime::transaction::persist::tests::dax_pmem_fsdax_persistent_data_stress'
REQUIRED = (*REGRESSIONS, *HARDWARE, STRESS)
SEED = '0x5eeddacc20260621'
SOFT_SKIP = re.compile(r'set WASMTIME_TEST_REAL_PMEM|set WASMTIME_DAX_STRESS_BYTES|'
                       r'WASMTIME_DAX_STRESS_.*(?:must|cannot)|requires real fsdax|'
                       r'(?im:^.*(?:skipping|skipped|soft.skip|non.dax fallback).*$)')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def utc():
    return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())


def cases():
    result = [dict(id='regression-' + str(i + 1), test=name, ignored=False, stress=None)
              for i, name in enumerate(REGRESSIONS)]
    result += [dict(id='fsdax-' + str(i + 1), test=name, ignored=True, stress=None) for i, name in enumerate(HARDWARE)]
    result += [dict(id=f'stress-{size}-t{trial}', test=STRESS, ignored=True, stress=size, trial=trial)
               for size in ('256MiB', '4GiB') for trial in range(1, 4)]
    return result


def expected_features(root):
    """Read the frozen builder's exact CC feature recipe without importing code."""
    tree = ast.parse((root / 'scripts/transaction-cc-bench.py').read_text())
    definitions = [node for node in tree.body if isinstance(node, ast.Assign)
                   and any(isinstance(t, ast.Name) and t.id == 'BASE_FEATURES' for t in node.targets)]
    require(len(definitions) == 1, 'missing or ambiguous frozen CC base feature recipe')
    base = ast.literal_eval(definitions[0].value)
    require(isinstance(base, (list, tuple)) and all(isinstance(x, str) for x in base), 'invalid CC base features')
    return [*base, 'transaction-cc-lockbased']


def verify_build(workspace):
    workspace = Path(workspace).resolve()
    build_path, freeze_path = workspace / 'build.json', workspace / 'source-freeze.json'
    build, frozen = json.loads(build_path.read_text()), json.loads(freeze_path.read_text())
    require(build['schema_version'] == frozen['schema_version'] == 1, 'unsupported final build/freeze schema')
    require(build['status'] in ('built', 'build-failures') and build.get('source_verified_after_build') is True,
            'all-component build has not finished source verification')
    require(digest(freeze_path) == build['source_freeze_sha256'], 'source freeze hash mismatch')
    roots = {k: Path(build['source_roots'][k]) for k in ('wasmtime', 'wasm_tools')}
    require(all(p.is_absolute() and p.resolve() == p for p in roots.values()), 'source roots must be canonical absolute paths')
    verify_sources(frozen, roots['wasmtime'], roots['wasm_tools'])
    rows = [row for row in build['jobs'] if row['id'] == 'cc-lockbased']
    require(len(rows) == 1, 'expected exactly one cc-lockbased job; no alternative artifact is allowed')
    job = rows[0]
    require(job['status'] == 'built' and job.get('exit_code') == 0 and job.get('tests') is True and job.get('native') is True,
            'cc-lockbased native libtest job did not build successfully')
    require(job['features'] == expected_features(roots['wasmtime']), 'cc-lockbased features differ from the frozen recipe')
    command = job['command']
    require(command[:2] == ['cargo', 'test'] and all(flag in command for flag in ('--release', '--locked', '--lib', '--no-run', '--no-default-features')),
            'cc-lockbased is not a locked release libtest build')
    require(command.count('--features') == 1 and command[command.index('--features') + 1] == ','.join(job['features']),
            'cc-lockbased feature command and recorded features disagree')
    artifacts = [a for a in job['artifacts'] if a['target'] == 'wasmtime']
    require(len(artifacts) == len(job['artifacts']) == 1, 'expected exactly the cc-lockbased wasmtime libtest artifact')
    artifact = artifacts[0]
    binary = Path(artifact['path'])
    require(binary == workspace / 'bin/cc-lockbased--wasmtime' and binary.resolve() == binary and not binary.is_symlink(),
            'libtest must be the exact copied cc-lockbased artifact')
    require(binary.is_file() and digest(binary) == artifact['sha256'], 'final libtest binary hash mismatch')
    require(job['logs'], 'cc-lockbased build logs are missing')
    for name, expected in job['logs'].items():
        require(Path(name).name == name and digest(workspace / 'logs' / name) == expected, 'build log hash mismatch: ' + name)
    require(build['lockfiles'] == {label: {name: value for name, value in frozen[label]['files'].items() if Path(name).name == 'Cargo.lock'}
                                   for label in roots}, 'build lockfile inventory differs from source freeze')
    compiler = Path(build['compiler']['path'])
    require(compiler.is_absolute() and digest(compiler) == build['compiler']['sha256'], 'compiler binary hash mismatch')
    for name, expected in build['cargo_configuration_hashes'].items():
        require(digest(name) == expected, 'build configuration changed: ' + name)
    return dict(build=build, frozen=frozen, roots=roots, job=job, binary=binary,
                identity=dict(build_sha256=digest(build_path), source_freeze_sha256=digest(freeze_path),
                              binary_sha256=digest(binary), compiler_sha256=digest(compiler),
                              runner_sha256=digest(Path(__file__)),
                              verification_helper_sha256=digest(Path(__file__).with_name('all_components_build.py'))))


def validate_inventory(all_output, ignored_output):
    def names(output):
        return Counter(line[:-6] for line in output.splitlines() if line.endswith(': test'))
    all_names, ignored_names = names(all_output), names(ignored_output)
    for name in REQUIRED:
        require(all_names[name] == 1, 'required exact test is missing or duplicated: ' + name)
        require(ignored_names[name] == int(name not in REGRESSIONS), 'required test ignore status differs: ' + name)
    return dict(required=list(REQUIRED), regular=list(REGRESSIONS), ignored=[*HARDWARE, STRESS],
                total_listed=sum(all_names.values()), total_ignored=sum(ignored_names.values()))


def validate_result(case, code, stdout, stderr):
    text = stdout + '\n' + stderr
    require(code == 0, 'test process exited with code ' + str(code))
    require(len(re.findall(r'^running 1 test\s*$', text, re.M)) == 1, 'test harness did not run exactly one test')
    require(len(re.findall(r'^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; \d+ filtered out;', text, re.M)) == 1,
            'expected exactly one passed test and no ignored/failed tests')
    require(case['test'] in text, 'exact required test name missing from output')
    require(SOFT_SKIP.search(text) is None, 'native PMem test returned through a skip/configuration path')
    observed = {}
    if case['test'] == HARDWARE[0]:
        marker = 'dax_pmem_flush_boundary_witness '
        witnesses = [line for line in text.splitlines() if marker in line]
        require(len(witnesses) == 1 and text.count(marker) == 1, 'missing or repeated native mapping mode witness')
        witness = witnesses[0]
        prefix = 'test ' + case['test'] + ' ... '
        if witness.startswith(prefix + marker):
            witness = witness[len(prefix):]
        require(witness.startswith(marker), 'unexpected native mapping witness prefix')
        require('mode=RequireDaxPmem flush_kind=X86Clwb' in witness and 'reopened_exact_bytes=true' in witness,
                'mapping mode/flush/reopen oracle mismatch')
        observed['mapping_witness'] = witness
    if case['stress']:
        summaries = [line for line in text.splitlines() if line.startswith('dax-stress root[')]
        require(len(summaries) == 1 and summaries[0].startswith('dax-stress root[0] '), 'expected one root[0] stress summary')
        line = summaries[0]
        fields = {}
        for field in ('target', 'objects', 'recovered', 'linear_samples', 'object_samples', 'linear_segments'):
            match = re.search(r'(?:^|\s)' + field + r'=(\d+)(?:MiB)?(?:\s|$)', line)
            require(match is not None, 'missing stress oracle: ' + field)
            fields[field] = int(match[1])
        require(fields['target'] == {'256MiB': 256, '4GiB': 4096}[case['stress']], 'stress byte budget did not match requested case')
        require(fields['objects'] == fields['recovered'] and fields['objects'] > 0, 'published/recovered object counts differ or are empty')
        require(all(fields[key] > 0 for key in ('linear_samples', 'object_samples', 'linear_segments')), 'stress samples/linear segments must be positive')
        observed.update(summary=line, counters=fields)
    return observed


def environment(case, data, inherited=None):
    env = dict(os.environ if inherited is None else inherited)
    for key in list(env):
        if key.startswith(('WASMTIME_DAX_STRESS_', 'WASMTIME_TRANSACTION_BENCH_')):
            del env[key]
    env.update(WASMTIME_TEST_REAL_PMEM='1', WASMTIME_TEST_DAX_PMEM_DIR=str(data), TMPDIR=str(data / 'tmp'))
    if case['stress']:
        env.update(WASMTIME_DAX_STRESS_BYTES=case['stress'], WASMTIME_DAX_STRESS_SEED=SEED,
                   WASMTIME_DAX_STRESS_OBJECT_ONLY='0', WASMTIME_DAX_STRESS_KEEP_FILES='0')
    return env


def placed_exec(record, command):
    require(command, 'missing placed test command')
    policy = subprocess.run(['numactl', '--show'], capture_output=True, text=True)
    nodes = re.search(r'^membind:\s*(.*)$', policy.stdout, re.M)
    mode = re.search(r'^policy:\s*(.*)$', policy.stdout, re.M)
    value = dict(affinity=sorted(os.sched_getaffinity(0)), membind_nodes=[int(x) for x in nodes[1].split()] if nodes else None,
                 memory_policy=mode[1].strip() if mode else None,
                 numactl_show=dict(exit_code=policy.returncode, stdout=policy.stdout, stderr=policy.stderr))
    save(record, value)
    validate_placement(value)
    os.execv(command[0], command)


def validate_placement(value):
    require(value['affinity'] == list(range(8)) and value['membind_nodes'] == [0]
            and value['memory_policy'] == 'bind' and value['numactl_show']['exit_code'] == 0,
            'native PMem process is not bound to CPUs0-7/node0')


def execute(command, output, env, timeout, cwd):
    """Preserve partial output and kill only this command's process group on timeout."""
    row = dict(command=command, started_utc=utc(), exit_code=None, timed_out=False)
    try:
        with Path(str(output) + '.stdout').open('xb') as stdout, Path(str(output) + '.stderr').open('xb') as stderr:
            process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stdout, stderr=stderr, start_new_session=True)
            try:
                row['exit_code'] = process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                row['timed_out'] = True
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    row['exit_code'] = process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    row['exit_code'] = process.wait()
    except OSError as error:
        row['execution_error'] = str(error)
    finally:
        row['completed_utc'] = utc()
        row['raw'] = {suffix: dict(path=str(Path(str(output) + '.' + suffix)), sha256=digest(Path(str(output) + '.' + suffix)))
                      for suffix in ('stdout', 'stderr') if Path(str(output) + '.' + suffix).is_file()}
        save(Path(str(output) + '.command.json'), row)
    return row


def read_output(output):
    return tuple(Path(str(output) + '.' + suffix).read_text(errors='replace') for suffix in ('stdout', 'stderr'))


def lock(stack, path):
    handle = stack.enter_context(path.open('a+'))
    fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)


def bound_command(binary, arguments, placement):
    return ['numactl', '--physcpubind=0-7', '--membind=0', sys.executable, str(Path(__file__).resolve()),
            '_placed-exec', '--record', str(placement), '--', str(binary), *arguments]


def run(args):
    require(args.execute, 'execution is opt-in: use run --execute only after final GC/build readiness')
    workspace = args.workspace.resolve()
    # Reserve the new receipt before any preflight failure can erase its context.
    output = args.output.resolve()
    declared = json.loads((workspace / 'build.json').read_text())
    outside(output, [Path(p) for p in declared['source_roots'].values()])
    require(not any(output.is_relative_to(workspace / name) for name in ('bin', 'logs', 'native-target', 'standalone-target')), 'output cannot modify build artifacts')
    require(args.timeout > 0, 'timeout must be positive')
    require(not output.exists(), 'qualification output must be fresh; old receipts are immutable')
    require(not output.is_relative_to(workspace / 'bin') and not workspace.is_relative_to(output), 'invalid qualification output path')
    output.mkdir(parents=True)
    save(output / 'planned-cases.json', cases())
    rows = [dict(case, status='not-run') for case in cases()]
    metadata = dict(schema_version=1, status='preflight', started_utc=utc(), planned_cases=13,
                    runner_sha256=digest(Path(__file__)), source_freeze_sha256=None,
                    scope='native DaxPmem qualification; not GC timing or power-cut durability',
                    debugger_execution_witness=False, debugger_limit='separate fresh-pins witness required')
    save(output / 'results.json', rows)
    save(output / 'metadata.json', metadata)
    try:
        verified = verify_build(workspace)
        build = verified['build']
        for name in ('build.json', 'source-freeze.json'):
            (output / name).write_bytes((workspace / name).read_bytes())
        require(not any(output.is_relative_to(root) for root in verified['roots'].values()), 'qualification outputs must be outside both source trees')
        binary = verified['binary']
        metadata.update(identity=verified['identity'], source_freeze_sha256=build['source_freeze_sha256'],
                        source_roots=build['source_roots'], compiler=build['compiler'], rustc=build['rustc'],
                        features=verified['job']['features'], build_command=verified['job']['command'],
                        build_environment=build['environment'], inherited_build_environment=build['inherited_build_environment'],
                        build_status=build['status'], unbuilt_jobs=[row['id'] for row in build['jobs'] if row['status'] != 'built'])
        base = args.pmem_dir
        require(base.is_absolute() and base.resolve() == base and base.is_dir() and base.stat().st_uid == os.getuid(),
                'PMem base must be an existing absolute non-symlink directory owned by this uid')
        outside(output, list(verified['roots'].values()))
        with ExitStack() as stack:
            lock(stack, workspace / '.all-components-run.lock')
            lock(stack, base / '.all-components.lock')
            lock(stack, output / '.lock')
            mount_command = ['findmnt', '-J', '-T', str(base), '-o', 'TARGET,SOURCE,FSTYPE,OPTIONS,UUID']
            mount_row = execute(mount_command, output / 'mount', dict(os.environ), 30, workspace)
            require(mount_row['exit_code'] == 0, 'mount inventory failed')
            mount = json.loads(read_output(output / 'mount')[0])['filesystems'][0]
            require(mount['fstype'] == 'xfs' and re.search(r'(^|,)dax(=always)?(,|$)', mount['options']), 'native PMem root must be XFS with DAX enabled')
            compiler_row = execute([build['compiler']['path'], '-vV'], output / 'compiler', dict(os.environ), 30, workspace)
            require(compiler_row['exit_code'] == 0 and read_output(output / 'compiler')[0].strip() == build['rustc'].strip(), 'compiler version differs from build receipt')
            pmem = Path(tempfile.mkdtemp(prefix='pmem-final-', dir=base))
            (pmem / 'tmp').mkdir(mode=0o700)
            metadata.update(pmem_child=str(pmem), mount=mount, uid=os.getuid(), gid=os.getgid(), status='inventory')
            save(output / 'metadata.json', metadata)
            (output / 'placement').mkdir()
            inventories = []
            for label, arguments in [('all', ['--list', '--format', 'terse']), ('ignored', ['--list', '--ignored', '--format', 'terse'])]:
                placement = output / 'placement' / (label + '.json')
                row = execute(bound_command(binary, arguments, placement), output / ('inventory-' + label), environment(dict(stress=None), pmem), args.timeout, workspace)
                inventories.append(row)
                require(row['exit_code'] == 0 and not row['timed_out'], 'test inventory command failed')
                validate_placement(json.loads(placement.read_text()))
            inventory = validate_inventory(read_output(output / 'inventory-all')[0], read_output(output / 'inventory-ignored')[0])
            save(output / 'test-inventory.json', inventory)
            metadata['status'] = 'running'
            save(output / 'metadata.json', metadata)
            for ordinal, case in enumerate(cases()):
                row = dict(case, status='failed', started_utc=utc())
                try:
                    fresh = verify_build(workspace)
                    require(fresh['identity'] == verified['identity'], 'frozen input identity changed before a case')
                    data = pmem / case['id']
                    data.mkdir(mode=0o700)
                    (data / 'tmp').mkdir(mode=0o700)
                    env = environment(case, data)
                    row['environment'] = {key: value for key, value in env.items() if key.startswith(('WASMTIME_TEST_', 'WASMTIME_DAX_STRESS_')) or key == 'TMPDIR'}
                    arguments = ['--exact', case['test'], '--nocapture', '--test-threads=1'] + (['--ignored'] if case['ignored'] else [])
                    placement = output / 'placement' / (case['id'] + '.json')
                    execution = execute(bound_command(binary, arguments, placement), output / case['id'], env, args.timeout, workspace)
                    row.update(execution=execution, exit_code=execution['exit_code'], data_dir=str(data))
                    require(not execution['timed_out'] and not execution.get('execution_error'), 'test process timed out or failed to start')
                    validate_placement(json.loads(placement.read_text()))
                    row['observed'] = validate_result(case, execution['exit_code'], *read_output(output / case['id']))
                    row['status'] = 'passed'
                except Exception as error:
                    row['error'] = repr(error)
                    row['traceback'] = traceback.format_exc()
                row['completed_utc'] = utc()
                rows[ordinal] = row
                save(output / 'results.json', rows)
                print(case['id'], row['status'], flush=True)
            after = verify_build(workspace)
            require(after['identity'] == verified['identity'], 'frozen input identity changed during qualification')
            metadata['verified_after'] = after['identity']
            metadata['leftover_files'] = [str(p.relative_to(pmem)) for p in sorted(pmem.rglob('*')) if p.is_file()]
            metadata['status'] = 'passed' if len(rows) == 13 and all(row['status'] == 'passed' for row in rows) else 'failed'
    except Exception as error:
        metadata.update(status='failed', error=repr(error), traceback=traceback.format_exc())
    finally:
        metadata['completed_utc'] = utc()
        metadata['passed_cases'] = sum(row['status'] == 'passed' for row in rows)
        metadata['failed_cases'] = sum(row['status'] == 'failed' for row in rows)
        metadata['not_run_cases'] = sum(row['status'] == 'not-run' for row in rows)
        metadata['attempted_cases'] = sum(row['status'] != 'not-run' for row in rows)
        save(output / 'metadata.json', metadata)
        files = {str(path.relative_to(output)): digest(path) for path in sorted(output.rglob('*')) if path.is_file() and path.name != 'artifact-sha256.json'}
        save(output / 'artifact-sha256.json', files)
    return int(metadata['status'] != 'passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    plan = sub.add_parser('plan', help='print the 13-case recipe without native execution or SSH')
    plan.add_argument('--output', type=Path)
    execute_parser = sub.add_parser('run')
    execute_parser.add_argument('--execute', action='store_true')
    execute_parser.add_argument('--workspace', type=Path, required=True)
    execute_parser.add_argument('--output', type=Path, required=True)
    execute_parser.add_argument('--pmem-dir', type=Path, default=Path('/mnt/wasmtime-optane-gc/wasmtime-gc-comparison-shisoft'))
    execute_parser.add_argument('--timeout', type=int, default=900)
    placed = sub.add_parser('_placed-exec', help=argparse.SUPPRESS)
    placed.add_argument('--record', type=Path, required=True)
    placed.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.action == 'plan':
        value = dict(schema_version=1, cases=cases(), required_tests=list(REQUIRED))
        if args.output:
            with args.output.open('x') as stream:
                json.dump(value, stream, indent=2)
                stream.write('\n')
        else:
            print(json.dumps(value, indent=2))
        return 0
    if args.action == '_placed-exec':
        placed_exec(args.record, args.command[1:] if args.command[:1] == ['--'] else args.command)
    return run(args)


if __name__ == '__main__':
    raise SystemExit(main())
