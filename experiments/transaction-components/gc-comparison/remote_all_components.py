#!/usr/bin/env python3
"""Serialized all-component campaign. Planning is pure Python; execution is opt-in."""
import argparse
from contextlib import ExitStack
import csv
import fcntl
import hashlib
import io
import itertools
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import signal
import subprocess
import sys
import time

from component_matrix import plan
from all_components_build import ROOT, canonical, digest, native_gc_profiles, outside, save, verify_sources

SUITE_PLACEMENTS = {suite: ['numactl', '--physcpubind=' + ('0-15' if suite == 'cc' else '0-7'), '--membind=0']
                    for suite in ('gc', 'gc-warmup', 'gc-moving', 'gc-moving-warmup', 'cc', 'logging', 'offset', 'probes')}
SEED = 20261111
CC_DEBUG = dict(zip(
    ('lockbased', 'nowait-abort', 'optimistic-validation', 'strict-2pl', 'timestamp-ordering', 'wait-die', 'wound-wait'),
    ('LockBased', 'NoWaitAbort', 'OptimisticValidation', 'StrictTwoPhaseLocking', 'TimestampOrdering', 'WaitDie', 'WoundWait')))
CC_NAMES = {'nowait-abort': 'no-wait', 'optimistic-validation': 'optimistic', 'timestamp-ordering': 'timestamp'}
CC_TEST = 'runtime::transaction::benchmark::transaction_cc_benchmark_driver'
PROBE_TARGETS = ('naming-policies', 'resolver-policies', 'encoding-policies')


def campaign_plan(seed=SEED):
    matrix = plan()
    profiles = {p['id']: p for p in native_gc_profiles(matrix)}
    cases = []

    def add(suite, key, **values):
        cases.append(dict(id=suite + '--' + key, suite=suite, status='not-yet-run',
                          placement=list(SUITE_PLACEMENTS[suite]), **values))

    for cell in matrix['native_composition_cells']:
        if cell['reasons']:
            cases.append(dict(id='native-gap--' + cell['id'], suite='native-gap',
                              status='unsupported', reasons=cell['reasons'], cell=cell))
            continue
        profile = profiles[cell['profile']]
        for workload, repetition in itertools.product(matrix['native_gc_workloads_per_cell'], range(1, 4)):
            key = '-'.join(str(workload[k]) for k in ('shape', 'nodes', 'scheduling', 'mode'))
            add('gc', f"{cell['id']}-{key}-r{repetition}", profile=profile,
                collector=cell['collector'], media=cell['media'], workload=workload, repetition=repetition,
                job='gc-' + profile['id'], target='wasmtime-gc-compare', contract='gc')
        for shape in ('alias', 'distinct'):
            add('gc-warmup', f"{cell['id']}-{shape}", profile=profile,
                collector=cell['collector'], media=cell['media'], repetition=1,
                workload=dict(shape=shape, nodes=128, scheduling='natural', mode='mutating'),
                job='gc-' + profile['id'], target='wasmtime-gc-compare', contract='gc')
    for profile in matrix['profiles']:
        if profile['addressing'] != 'table':
            continue
        cc = CC_NAMES.get(profile['cc'], profile['cc'])
        policy = ('mvcc-' if profile['visibility'] == 'mvcc' else '') + cc
        for media, workload, workers, repetition in itertools.product(
                ('volatile', 'file-nvme', 'file-optane'), matrix['separate_suites']['concurrency']['workloads'],
                (1, 2, 4, 8, 16), range(1, 4)):
            add('cc', f'{policy}-{media}-{workload}-w{workers}-r{repetition}',
                profile=profile, policy=policy, media=media, workload=workload, workers=workers,
                repetition=repetition, job='cc-' + policy, target='wasmtime', contract='cc')
    for media in ('file-nvme', 'file-optane'):
        for repetition in range(1, 4):
            add('logging', f'{media}-compare-r{repetition}', media=media, repetition=repetition,
                job='logging', target='policy-store', contract='logging')
        add('logging', media + '-crash-qualification', media=media, job='logging-tests',
            target='policy-store', contract='tests')
        for addressing in ('table', 'offset'):
            add('offset', f'{addressing}-{media}-relocate', media=media,
                job='offset-' + addressing, target='relocate', contract='offset')
            # The library harness has no tests; qualification lives in the integration target.
            add('offset', f'{addressing}-{media}-collector-qualification', media=media,
                job='offset-tests-' + addressing, target='collector', contract='tests')
    for combination in matrix['separate_suites']['auxiliary_probes']['combinations']:
        key = '-'.join(combination)
        for target in PROBE_TARGETS:
            add('probes', key + '-' + target, media='volatile', job='probe-' + key,
                target=target, contract='tests')
    # Only Retained admits native direct-offset movement. Keep the other outcomes explicit.
    for profile in profiles.values():
        if not profile['moving_offsets']:
            continue
        for media in ('file-nvme', 'file-optane'):
            cell_id = f"{profile['id']}-retained-{media}-original"
            for workload, repetition in itertools.product(matrix['native_gc_workloads_per_cell'], range(1, 4)):
                key = '-'.join(str(workload[k]) for k in ('shape', 'nodes', 'scheduling', 'mode'))
                add('gc-moving', f'{cell_id}-{key}-r{repetition}', profile=profile,
                    collector='retained', media=media, workload=workload, repetition=repetition,
                    job='gc-' + profile['id'], target='wasmtime-gc-compare', contract='gc')
            for shape in ('alias', 'distinct'):
                add('gc-moving-warmup', f'{cell_id}-{shape}', profile=profile,
                    collector='retained', media=media, repetition=1,
                    workload=dict(shape=shape, nodes=128, scheduling='natural', mode='mutating'),
                    job='gc-' + profile['id'], target='wasmtime-gc-compare', contract='gc')
        for collector, media in itertools.product(('reference', 'parallel'), ('file-nvme', 'file-optane')):
            reason = {'reference': 'Reference cannot move direct offsets',
                      'parallel': 'ParallelSnapshot unavailable with transaction-gc-offset-moving'}[collector]
            cases.append(dict(id=f"moving-gap--{profile['id']}-{collector}-{media}", suite='moving-gap',
                              status='unsupported', reasons=[reason]))
    for check in ('mapping', 'commit', 'growth', 'zero-capacity', 'chunk-reuse', 'recovery', 'stress', 'clwb-sfence-execution'):
        cases.append(dict(id='pmem--' + check, suite='pmem', status='not-yet-run',
                          reasons=['separate RequireDaxPmem/X86Clwb qualification; file-on-DAX is not this test']))
    ids = [c['id'] for c in cases]
    expected_counts = {'gc': 5040, 'gc-moving': 840, 'gc-warmup': 336, 'gc-moving-warmup': 56}
    if len(ids) != len(set(ids)) or any(sum(c['suite'] == suite for c in cases) != count
                                       for suite, count in expected_counts.items()):
        raise ValueError('planner scope changed: review exact campaign identities')
    runnable = [c for c in cases if 'contract' in c]
    random.Random(seed).shuffle(runnable)
    # Warmups have their own ledger entries and run before measurements.
    runnable.sort(key=lambda c: not c['suite'].endswith('-warmup'))
    return dict(schema_version=1, seed=seed, matrix=matrix, suite_placements=SUITE_PLACEMENTS,
                native_gc_profiles=list(profiles.values()), native_gc_builds=42,
                measured_gc_trials=5880, gc_suite_counts=expected_counts,
                recipe=dict(commits=64, log_blocks=4096, warmup_ms=100, measure_ms=500),
                cases=cases, execution_order=[c['id'] for c in runnable],
                unavailable_counters=['physical media traffic', 'native GC conflict/retry counts',
                                      'standalone logging internal recovery latency (inspect process wall time only)'])


def expected_components(profile):
    return dict(concurrency_control=CC_DEBUG[profile['cc']],
                visibility='Mvcc' if profile['visibility'] == 'mvcc' else 'SingleVersion',
                addressing='PersistentOffset' if profile['addressing'] == 'offset' else 'ObjectTable')


def graph_oracle(workload, commits):
    n, scalar = workload['nodes'], 84 + commits
    alias = workload['shape'] == 'alias'
    checksum = scalar + n * (n - 1) // 2
    return dict(scalar=scalar, array_checksum=n * scalar if alias else checksum,
                node_count=2 if alias else n, node_checksum=scalar + 7 if alias else checksum,
                root_aliases=n if alias else 1, cycle_closed=1)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def uint(value, label):
    require(type(value) is int and value >= 0, f'{label}: expected nonnegative integer')
    return value


def validate_gc(result, case, data_dir):
    require(result['schema_version'] == 1, 'GC schema mismatch')
    require(result['compiled_components'] == expected_components(case['profile']), 'compiled components mismatch')
    w, p, tx, gc = case['workload'], result['parameters'], result['transactions'], result['gc']
    moving = case['profile']['moving_offsets']
    require(type(moving) is bool and moving == ('moving-offsets' in case['profile']['features']),
            'moving build feature mismatch')
    require(not moving or (case['profile']['addressing'] == 'offset' and case['collector'] == 'retained'),
            'unsupported native moving collector/addressing')
    for key, expected in dict(collector=case['collector'], shape=w['shape'], nodes_argument=w['nodes'],
                              scheduling=w['scheduling'], mode=w['mode'], trial=case['repetition'],
                              log_blocks=4096, data_dir=str(data_dir), offsets=case['profile']['addressing'] == 'offset',
                              moving_offsets=moving,
                              collector_supports_moving_objects=case['profile']['addressing'] == 'table' or moving,
                              mvcc=case['profile']['visibility'] == 'mvcc').items():
        require(type(p[key]) is type(expected) and p[key] == expected, f'parameter mismatch: {key}')
    wanted = 64 if w['mode'] == 'mutating' else 0
    for name in ('requested_commits', 'performed_commits'):
        require(tx[name] == wanted, 'matched work mismatch: ' + name)
    require(tx['commits_argument'] == 64, 'commits argument mismatch')
    during = uint(tx['during_gc'], 'during_gc')
    require(during + uint(tx['after_gc'], 'after_gc') == wanted, 'transaction accounting mismatch')
    interleave = w['scheduling'] == 'natural' and case['collector'] != 'reference'
    require(p['interleave_transactions'] is interleave, 'interleave capability mismatch')
    require(p['max_slices'] == (1 if interleave else None), 'scheduling capability mismatch')
    if not interleave:
        require(during == 0, 'synchronous collector claimed interleaved progress')
    outputs = result['outputs']
    for name in ('after', 'reopened', 'expected_final'):
        require(outputs[name] == graph_oracle(w, wanted), f'graph oracle mismatch: {name}')
    require(outputs['before'] == graph_oracle(w, 0), 'graph oracle mismatch: before')
    live = graph_oracle(w, 0)['node_count'] + 1
    upper = live + (8 if p['offsets'] and interleave and during > 0 else 0)
    marked = uint(gc['marked_objects'], 'marked_objects')
    require(gc['graph_live_objects'] == live and gc['marked_fixture_upper'] == upper, 'graph bounds mismatch')
    require(live <= marked <= upper and gc['conservative_marked_excess'] == marked - live, 'marked count mismatch')
    require(result['reopen']['exclusive_precision_check_marked'] == (live if marked > live else None), 'precision oracle mismatch')
    # Chunk entries are logical report entries, not distinct chunks or device writes.
    for key in ('reclaimed_chunk_entries', 'copied_objects', 'copied_record_bytes', 'durable_batches'):
        uint(gc['counters'][key], 'gc.counters.' + key)
    for key in ('calls', 'wall_interval_ns', 'api_time_sum_ns', 'max_public_call_ns'):
        uint(gc[key], 'gc.' + key)
    require(gc['calls'] > 0, 'no GC calls')
    windows = gc['application_unavailable_windows']
    require(uint(windows['max_ns'], 'window max') >= gc['max_public_call_ns'], 'window omitted public call')
    require(uint(windows['total_ns'], 'window total') >= gc['api_time_sum_ns'], 'window omitted API time')
    require(uint(result['gc_plus_all_transactions_wall_ns'], 'matched time') >= gc['wall_interval_ns'], 'matched time too small')
    require(gc['timing']['residuals_valid'] is True, 'GC overall timing residuals invalid')
    require(gc['first_call_details']['timing']['residuals_valid'] is True, 'GC first-call timing residuals invalid')
    require(gc['peak_call_details']['timing']['residuals_valid'] is True, 'GC peak-call timing residuals invalid')
    require(windows['winning_interval']['timing']['residuals_valid'] is True, 'GC winning-window timing residuals invalid')
    return result


def validate_cc(records, case):
    require(len(records) == 3, 'expected driver, one cell/skip, complete')
    driver, row, complete = records
    require(all(r['schema_version'] == 2 for r in records), 'CC schema mismatch')
    require(driver['record_type'] == 'driver' and driver['compiled_policy'] == case['policy'], 'CC compiled policy mismatch')
    require(uint(driver['available_parallelism'], 'CC available_parallelism') > 0, 'CC availability must be positive')
    require(driver['gc_policy_mode'] in ('current-state-only', 'mvcc-compliant'), 'unknown CC GC policy')
    cc = CC_NAMES.get(case['profile']['cc'], case['profile']['cc'])
    features = ['transaction-cc-' + case['profile']['cc']]
    if case['profile']['visibility'] == 'mvcc':
        features.append('transaction-mvcc')
    for obj in (driver, row['spec']):
        require(obj['visibility_mode'] == case['profile']['visibility'] and obj['concurrency_control'] == cc,
                'CC component mismatch')
        require(sorted(obj['compiled_features']) == sorted(features), 'CC compiled feature mismatch')
    spec = row['spec']
    for key, value in dict(policy=case['policy'], backend='vmemory' if case['media'] == 'volatile' else 'file-backed',
                           workload=case['workload'], workers=case['workers'], repetition=0,
                           seed=0x5EED5EEDD15CA11E).items():
        require(spec[key] == value, 'CC case mismatch: ' + key)
    require(complete['record_type'] == 'complete' and complete['policy'] == case['policy'], 'CC incomplete')
    skipped = row['record_type'] == 'skipped_cell'
    require(row['record_type'] in ('cell', 'skipped_cell'), 'CC failure record')
    require(complete['completed_cells'] == int(not skipped) and complete['skipped_cells'] == int(skipped)
            and complete['tfunc_controls'] == 0, 'CC counts mismatch')
    if skipped:
        require(case['workers'] > driver['available_parallelism'] and bool(row['reason']), 'unexpected CC skip')
    else:
        require(case['workers'] <= driver['available_parallelism'], 'CC cell exceeds actual available parallelism')
        validate_cc_metrics(row['metrics'], driver['gc_policy_mode'], case['workload'])
    return ('unsupported' if skipped else 'passed'), records


def validate_attempt_counts(counts, label):
    for name in ('attempts', 'successful_attempts', 'conflict_aborts', 'committed_operations', 'retries', 'unexpected_errors'):
        require(uint(counts[name], label + '.' + name) <= (1 << 64) - 1, 'CC count exceeds u64')
    require(counts['attempts'] == counts['successful_attempts'] + counts['conflict_aborts'], label + ': attempt identity mismatch')
    require(counts['committed_operations'] == counts['successful_attempts'], label + ': committed identity mismatch')
    require(counts['retries'] == counts['attempts'] - counts['committed_operations'], label + ': retry identity mismatch')
    require(counts['unexpected_errors'] == 0, label + ': unexpected errors')


def finite_rate(value, label):
    require(type(value) in (int, float) and 0 <= value <= sys.float_info.max and math.isfinite(value),
            label + ': expected finite nonnegative rate')


def validate_cc_metrics(metrics, policy, workload):
    require(type(metrics) is dict, 'missing CellMetrics')
    require(type(metrics['requested_elapsed_ns']) is int and metrics['requested_elapsed_ns'] == 500_000_000,
            'CC requested measurement duration mismatch')
    elapsed = uint(metrics['effective_elapsed_ns'], 'CC effective_elapsed_ns')
    require(0 < elapsed <= (1 << 64) - 1, 'CC effective measurement duration must be positive u64')
    counts = metrics['counts']
    validate_attempt_counts(counts, 'CC counts')
    for name, count in [('attempts_per_second', 'attempts'), ('committed_operations_per_second', 'committed_operations')]:
        finite_rate(metrics[name], 'CC ' + name)
        require(math.isclose(metrics[name], counts[count] * 1e9 / elapsed, rel_tol=1e-9, abs_tol=1e-9),
                'CC throughput/count/duration mismatch: ' + name)
    for name in ('p50_ns', 'p95_ns', 'p99_ns'):
        if metrics[name] is not None:
            uint(metrics[name], 'CC ' + name)
    for name in ('min_max_ratio', 'coefficient_of_variation'):
        value = metrics['fairness'][name]
        if value is not None:
            finite_rate(value, 'CC fairness.' + name)
    gc = metrics['gc']
    for name in ('barriers', 'total_ns', 'max_pause_ns'):
        uint(gc[name], 'CC GC.' + name)
    finite_rate(gc['elapsed_share'], 'CC GC elapsed_share')
    require(gc['policy_mode'] == policy, 'driver/metrics GC policy mismatch')
    for name in ('created', 'opportunistically_pruned', 'barrier_pruned', 'resident_after_final_barrier'):
        uint(metrics['versions'][name], 'CC versions.' + name)
    schedules = metrics['schedules_per_second']
    if schedules is not None:
        finite_rate(schedules, 'CC schedule rate')
    restore = metrics['restore']
    require((restore is not None) == (workload == 'write-skew') and (schedules is not None) == (workload == 'write-skew'),
            'CC write-skew schedule/restore fields mismatch')
    if restore is not None:
        validate_attempt_counts(restore['counts'], 'CC restore counts')
        for name in ('p50_ns', 'p95_ns', 'p99_ns'):
            if restore[name] is not None:
                uint(restore[name], 'CC restore.' + name)
    # A measured anomaly is evidence for the report, never a reason to drop a cell.
    require(type(metrics['anomalous_conflict']) is bool, 'CC anomaly flag must be boolean')


def validate_tests(stdout):
    counts = re.findall(r'test result: ok\. (\d+) passed; 0 failed; (\d+) ignored;', stdout)
    require(bool(counts) and sum(int(n) for n, _ in counts) > 0, 'no passing tests (empty/filtered harness)')
    return counts


def validate_logging(stdout):
    rows = list(csv.DictReader(io.StringIO(stdout)))
    expected = set(itertools.product(('commit', 'lookup', 'abort'), ('zero', 'redo', 'undo')))
    require(len(rows) == 9 and {(r['phase'], r['logging']) for r in rows} == expected, 'logging CSV coverage mismatch')
    for row in rows:
        require(row['object_table'] == 'indexed', 'logging finder substitution')
        for key, value in row.items():
            if key not in ('phase', 'logging', 'object_table'):
                require(value.isdecimal(), 'invalid logging counter: ' + key)
        require(int(row['operations']) == {'commit': 8, 'lookup': 100, 'abort': 1}[row['phase']], 'logging recipe mismatch')
    return rows


def validate_offset(stdout, case):
    match = re.search(r'addressing=(\w+), before=(0x[0-9a-f]+), after=(0x[0-9a-f]+)', stdout)
    report = re.search(r'copied=(\d+), rewritten_slots=(\d+), resident_object_entries=(\d+)', stdout)
    require(match is not None and report is not None, 'offset report fields missing')
    require('cycle, aliases and retained graph recovered' in stdout, 'offset recovery oracle missing')
    offsets = case['job'] == 'offset-offset'
    require(match[1] == ('RewriteAtSafepoint' if offsets else 'StableNames'), 'standalone addressing substitution')
    require((int(match[2], 16) != int(match[3], 16)) == offsets, 'unexpected reference relocation')
    require(tuple(map(int, report.groups())) == ((2, 2, 0) if offsets else (2, 0, 2)), 'offset relocation counters mismatch')
    return dict(addressing=match[1], copied=int(report[1]), rewritten_slots=int(report[2]), resident_object_entries=int(report[3]))


def qualification(path, freeze_hash):
    value = json.loads(path.read_text())
    require(value['source_freeze_sha256'] == freeze_hash, 'qualification belongs to different source')
    for gate in ('final_gc', 'pmem_debug'):
        require(value[gate]['status'] == 'passed' and value[gate]['evidence'], f'{gate} not qualified')
        for evidence in value[gate]['evidence']:
            source = Path(evidence['path'])
            if not source.is_absolute():
                source = path.parent / source
            require(digest(source) == evidence['sha256'], f'{gate} evidence hash mismatch')
    return value


def lock(stack, path):
    stream = stack.enter_context(path.open('a+'))
    fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)


def store_metadata(path):
    require(path.is_absolute() and path.resolve() == path and path.is_dir(), 'use existing absolute non-symlink owned data directories')
    require(path.stat().st_uid == os.getuid(), 'data directory is not owned by current uid')
    command = ['findmnt', '-J', '-T', str(path), '-o', 'TARGET,SOURCE,FSTYPE,OPTIONS,UUID']
    mount = json.loads(subprocess.check_output(command, text=True))['filesystems'][0]
    devices = json.loads(subprocess.check_output(
        ['lsblk', '-J', '-s', '-o', 'NAME,PATH,TYPE,TRAN,MODEL', mount['source']], text=True))
    return dict(path=str(path), device=path.stat().st_dev, mount=mount, devices=devices)


def placed_exec(record, command):
    """Observe affinity/policy after numactl, then replace this process with the driver."""
    require(bool(command), 'missing placed executable')
    policy = subprocess.run(['numactl', '--show'], capture_output=True, text=True)
    nodes = re.search(r'^membind:\s*(.*)$', policy.stdout, re.MULTILINE)
    mode = re.search(r'^policy:\s*(.*)$', policy.stdout, re.MULTILINE)
    observed = dict(affinity=sorted(os.sched_getaffinity(0)),
                    memory_policy=mode[1].strip() if mode else None,
                    membind_nodes=[int(n) for n in nodes[1].split()] if nodes else None,
                    numactl_show=dict(exit_code=policy.returncode, stdout=policy.stdout, stderr=policy.stderr))
    save(record, observed)
    require(policy.returncode == 0 and observed['membind_nodes'] is not None, 'cannot observe NUMA placement')
    os.execv(command[0], command)


def validate_placement(observed, case):
    require(case['placement'] == SUITE_PLACEMENTS[case['suite']], 'case placement differs from suite contract')
    expected_cpus = list(range(16 if case['suite'] == 'cc' else 8))
    require(observed['affinity'] == expected_cpus and observed['membind_nodes'] == [0], 'actual placement mismatch')
    require(observed['memory_policy'] == 'bind', 'actual NUMA policy is not bind')
    require(observed['numactl_show']['exit_code'] == 0, 'NUMA observation failed')


def execute(command, environment, stdout, stderr, timeout):
    """Stream raw bytes to disk; kill the entire process group on timeout/interrupt."""
    start = time.monotonic()
    with stdout.open('xb') as out, stderr.open('xb') as err:
        process = subprocess.Popen(command, env=environment, stdout=out, stderr=err, start_new_session=True)
        try:
            code = process.wait(timeout=timeout)
            return dict(exit_code=code, timed_out=False, wall_seconds=time.monotonic() - start)
        except BaseException as error:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            if isinstance(error, subprocess.TimeoutExpired):
                return dict(exit_code=process.returncode, timed_out=True, wall_seconds=time.monotonic() - start)
            raise


def artifact_for(build, case):
    matches = [a for j in build['jobs'] if j['id'] == case['job'] and j['status'] == 'built'
               for a in j['artifacts'] if a['target'] == case['target']]
    require(len(matches) == 1, f"executable unavailable: {case['job']}/{case['target']}")
    require(digest(matches[0]['path']) == matches[0]['sha256'], 'binary hash changed')
    return matches[0]


def run_case(case, build, attempt, data, timeout):
    row = dict(case_id=case['id'], placement=case['placement'], status='failed', commands=[], raw=[],
               started_utc=time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()))
    save(attempt / 'started.json', row)
    try:
        artifact = artifact_for(build, case)
        row['binary'] = artifact
        store = data / 'store'
        tmp = data / 'tmp'
        tmp.mkdir(parents=True, exist_ok=False)
        environment = dict(os.environ, TMPDIR=str(tmp))
        # PMem-only flags must never accidentally convert a file suite into native tests.
        for key in list(environment):
            if key.startswith(('WASMTIME_TEST_', 'WASMTIME_DAX_', 'WASMTIME_TRANSACTION_BENCH_')):
                environment.pop(key)
        placement = case['placement']
        command = [*placement, artifact['path']]
        contract = case['contract']
        if contract == 'gc':
            w = case['workload']
            command += ['--collector', case['collector'], '--shape', w['shape'], '--nodes', str(w['nodes']),
                        '--scheduling', w['scheduling'], '--mode', w['mode'], '--commits', '64',
                        '--trial', str(case['repetition']), '--log-blocks', '4096', '--data-dir', str(data)]
        elif contract == 'cc':
            request = dict(schema_version=2, expected_policy=case['policy'], warmup_ms=100, measure_ms=500,
                           repetitions=1, backends=['vmemory' if case['media'] == 'volatile' else 'file-backed'],
                           workloads=[case['workload']], workers=[case['workers']], seed=0x5EED5EEDD15CA11E,
                           gc_commit_interval=4096, include_tfunc_control=False)
            save(attempt / 'request.json', request)
            environment.update(WASMTIME_TRANSACTION_BENCH_REQUEST=str(attempt / 'request.json'),
                               WASMTIME_TRANSACTION_BENCH_OUTPUT=str(attempt / 'driver.jsonl'))
            command += ['--exact', CC_TEST, '--ignored', '--nocapture', '--test-threads=1']
        elif contract == 'logging':
            command += ['compare', str(store), '--transactions', '8', '--lookups', '100']
        elif contract == 'offset':
            command += [str(store)]
        else:
            command += ['--nocapture', '--test-threads=1']
        row['environment'] = {k: v for k, v in environment.items() if k == 'TMPDIR' or k.startswith('WASMTIME_TRANSACTION_BENCH_')}

        def invoke(cmd, label):
            observed_path = attempt / (label + '.placement.json')
            placed = [*placement, sys.executable, str(Path(__file__).resolve()), 'exec-placed',
                      '--record', str(observed_path), '--', *cmd[len(placement):]]
            row['commands'].append(placed)
            save(attempt / 'started.json', row)
            stdout, stderr = (attempt / (label + suffix) for suffix in ('.stdout', '.stderr'))
            outcome = execute(placed, environment, stdout, stderr, timeout)
            raw = dict(label=label, **outcome, stdout=dict(path=str(stdout), sha256=digest(stdout)),
                       stderr=dict(path=str(stderr), sha256=digest(stderr)))
            row['raw'].append(raw)
            if observed_path.exists():
                observed = json.loads(observed_path.read_text())
                raw['placement'] = dict(path=str(observed_path), sha256=digest(observed_path), observed=observed)
            require(outcome['exit_code'] == 0 and not outcome['timed_out'], f'{label}: process failed or timed out')
            require('placement' in raw, f'{label}: actual placement evidence missing')
            validate_placement(raw['placement']['observed'], case)
            return stdout.read_text()

        stdout = invoke(command, 'main')
        row['status'] = 'passed'
        if contract == 'gc':
            row['result'] = validate_gc(json.loads(stdout), case, data)
        elif contract == 'cc':
            validate_tests(stdout)
            raw = attempt / 'driver.jsonl'
            row['driver_jsonl'] = dict(path=str(raw), sha256=digest(raw))
            row['status'], row['result'] = validate_cc([json.loads(line) for line in raw.read_text().splitlines()], case)
            row['report_flags'] = ['anomalous_conflict'] if any(
                r.get('metrics', {}).get('anomalous_conflict') is True for r in row['result']) else []
        elif contract == 'logging':
            row['result'] = validate_logging(stdout)
            row['recovery_scope'] = 'inspect process wall time includes startup, open, graph validation and printing'
            for policy in ('zero', 'redo', 'undo'):
                recovered = invoke([*placement, artifact['path'], 'inspect', str(store / policy)], 'recovery-' + policy)
                require('values=[92, 208]' in recovered and 'object-table=indexed' in recovered, 'logging recovery oracle mismatch')
        elif contract == 'offset':
            row['result'] = validate_offset(stdout, case)
        else:
            row['test_counts'] = validate_tests(stdout)
    except (OSError, ValueError, KeyError, TypeError) as error:
        row['status'] = 'failed'
        row['error'] = str(error)
    row['completed_utc'] = time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())
    save(attempt / 'result.json', row)
    return row


def attempts_for(output, case):
    directory = output / 'attempts' / case['id']
    return sorted(directory.glob('[0-9][0-9][0-9][0-9][0-9][0-9]')) if directory.exists() else []


def verify_raw(row):
    artifacts = [a for raw in row.get('raw', []) for a in (raw['stdout'], raw['stderr'])]
    artifacts.extend(raw['placement'] for raw in row.get('raw', []) if 'placement' in raw)
    if 'driver_jsonl' in row:
        artifacts.append(row['driver_jsonl'])
    for artifact in artifacts:
        require(digest(artifact['path']) == artifact['sha256'], 'raw evidence changed: ' + artifact['path'])


def verify_terminal(row, case, build):
    verify_raw(row)
    require(row['case_id'] == case['id'], 'terminal case identity mismatch')
    if row['status'] not in ('passed', 'unsupported'):
        return
    require(row.get('binary') == artifact_for(build, case), 'terminal executable mismatch')
    raw = row['raw']
    require(bool(raw) and all(r['exit_code'] == 0 and not r['timed_out'] for r in raw), 'terminal process was unsuccessful')
    require(row['placement'] == case['placement'], 'terminal suite placement mismatch')
    for entry in raw:
        observed = json.loads(Path(entry['placement']['path']).read_text())
        require(observed == entry['placement']['observed'], 'terminal placement differs from raw evidence')
        validate_placement(observed, case)
    stdout = Path(raw[0]['stdout']['path']).read_text()
    contract = case['contract']
    status = 'passed'
    if contract == 'gc':
        result = validate_gc(json.loads(stdout), case, Path(row['environment']['TMPDIR']).parent)
        require(row['result'] == result, 'terminal GC result differs from raw evidence')
    elif contract == 'cc':
        validate_tests(stdout)
        records = [json.loads(line) for line in Path(row['driver_jsonl']['path']).read_text().splitlines()]
        status, result = validate_cc(records, case)
        require(row['result'] == result, 'terminal CC result differs from raw evidence')
    elif contract == 'logging':
        require(row['result'] == validate_logging(stdout) and len(raw) == 4, 'terminal logging result incomplete')
        for recovery in raw[1:]:
            text = Path(recovery['stdout']['path']).read_text()
            require('values=[92, 208]' in text and 'object-table=indexed' in text, 'terminal logging recovery mismatch')
    elif contract == 'offset':
        require(row['result'] == validate_offset(stdout, case), 'terminal offset result mismatch')
    else:
        validate_tests(stdout)
    require(row['status'] == status, 'terminal outcome differs from raw evidence')


def coverage(output, campaign):
    rows = []
    counts = {}
    suite_placements = {suite: dict(required=placement, observed=[])
                        for suite, placement in SUITE_PLACEMENTS.items()}
    for case in campaign['cases']:
        attempts = attempts_for(output, case)
        row = dict(case_id=case['id'], suite=case['suite'], status=case['status'], reasons=case.get('reasons', []),
                   attempts=[str(a) for a in attempts])
        if 'placement' in case:
            row['placement'] = case['placement']
        if attempts:
            path = attempts[-1] / 'result.json'
            if path.exists():
                result = json.loads(path.read_text())
                row.update(status=result['status'], result_path=str(path))
                if 'report_flags' in result:
                    row['report_flags'] = result['report_flags']
                for raw in result.get('raw', []):
                    if 'placement' in raw:
                        actual = {k: raw['placement']['observed'][k] for k in ('affinity', 'membind_nodes', 'memory_policy')}
                        observations = suite_placements[case['suite']]['observed']
                        if actual not in observations:
                            observations.append(actual)
            else:
                row['status'] = 'interrupted'
        rows.append(row)
        suite = counts.setdefault(case['suite'], {})
        suite[row['status']] = suite.get(row['status'], 0) + 1
    value = dict(schema_version=1, suites=counts, cases=rows, suite_placements=suite_placements,
                 complete=all(r['status'] in ('passed', 'unsupported') for r in rows))
    save(output / 'coverage.json', value)
    return value


def run(args):
    workspace = args.workspace.resolve()
    build_path = workspace / 'build.json'
    build = json.loads(build_path.read_text())
    require(build['status'] in ('built', 'build-failures') and build.get('source_verified_after_build') is True,
            'build did not finish source verification')
    freeze_path = workspace / 'source-freeze.json'
    require(digest(freeze_path) == build['source_freeze_sha256'], 'source freeze hash mismatch')
    frozen = json.loads(freeze_path.read_text())
    verify_sources(frozen, Path(build['source_roots']['wasmtime']), Path(build['source_roots']['wasm_tools']))
    gates = qualification(args.qualification.resolve(), build['source_freeze_sha256'])
    output = outside(args.output, [Path(p) for p in build['source_roots'].values()])
    require(not output.is_relative_to(workspace / 'bin') and not workspace.is_relative_to(output), 'invalid results location')
    output.mkdir(parents=True, exist_ok=True)
    with ExitStack() as stack:
        lock(stack, workspace / '.all-components-run.lock')
        lock(stack, output / '.lock')
        stores = {name: store_metadata(path) for name, path in [('file-nvme', args.nvme_dir), ('file-optane', args.optane_dir)]}
        require(stores['file-nvme']['device'] != stores['file-optane']['device'], 'NVMe and Optane must be different mounted filesystems')
        require('/dev/nvme' in json.dumps(stores['file-nvme']['devices']), 'NVMe directory does not resolve to an NVMe block device')
        optane = stores['file-optane']['mount']
        require(optane['fstype'] == 'xfs' and re.search(r'(^|,)dax(=always)?(,|$)', optane['options']), 'Optane file suite requires XFS with DAX enabled')
        for path in (args.nvme_dir, args.optane_dir):
            lock(stack, path / '.all-components.lock')
        campaign = campaign_plan()
        identity = dict(build_sha256=digest(build_path), source_freeze_sha256=digest(freeze_path),
                        runner_sha256=digest(Path(__file__)), helper_sha256=digest(Path(__file__).with_name('all_components_build.py')),
                        campaign_sha256=hashlib.sha256(canonical(campaign)).hexdigest(), stores=stores,
                        qualification=gates, suite_placements=SUITE_PLACEMENTS, host=platform.node())
        if (output / 'identity.json').exists():
            require(json.loads((output / 'identity.json').read_text()) == identity, 'resume identity changed; use a new campaign directory')
        else:
            require(not (output / 'attempts').exists(), 'unbound attempt directory')
            require(not any(p.name != '.lock' for p in output.iterdir()), 'new campaign output directory must be empty')
            save(output / 'identity.json', identity)
            save(output / 'planned-cases.json', campaign)
            save(output / 'host.json', dict(platform=platform.platform(),
                 allowed_affinity=sorted(os.sched_getaffinity(0)),
                 cpuinfo=Path('/proc/cpuinfo').read_text(),
                 numa=subprocess.check_output(['numactl', '--hardware'], text=True),
                 load_before=Path('/proc/loadavg').read_text()))
        selected = set(args.suites.split(','))
        require(selected <= set(SUITE_PLACEMENTS), 'unknown suite')
        cases = {c['id']: c for c in campaign['cases']}
        coverage(output, campaign)
        completed = 0
        for case_id in campaign['execution_order']:
            case = cases[case_id]
            if case['suite'] not in selected:
                continue
            attempts = attempts_for(output, case)
            if attempts:
                last = attempts[-1] / 'result.json'
                if last.exists():
                    result = json.loads(last.read_text())
                    verify_terminal(result, case, build)
                    if result['status'] in ('passed', 'unsupported') or not args.retry_failed:
                        continue
                else:
                    # Preserve an interrupted attempt and its partial raw files. Never reuse its store.
                    interrupted = json.loads((attempts[-1] / 'started.json').read_text()) if (attempts[-1] / 'started.json').exists() else dict(case_id=case_id)
                    interrupted.update(status='failed', error='interrupted before terminal result')
                    save(last, interrupted)
                    if not args.retry_failed:
                        continue
            attempt = output / 'attempts' / case_id / f'{len(attempts) + 1:06d}'
            attempt.mkdir(parents=True, exist_ok=False)
            media = case.get('media', 'volatile')
            base = args.optane_dir if media == 'file-optane' else args.nvme_dir
            campaign_key = hashlib.sha256(str(output).encode()).hexdigest()[:16]
            data = base / ('all-components-' + campaign_key) / case_id / attempt.name
            data.mkdir(parents=True, exist_ok=False)
            result = run_case(case, build, attempt, data, args.timeout)
            completed += 1
            if completed % 25 == 0:
                coverage(output, campaign)
            print(case_id, result['status'], result.get('error', ''), flush=True)
        final = coverage(output, campaign)
        save(output / 'last-invocation.json', dict(suites=sorted(selected),
             retry_failed=args.retry_failed, timeout_seconds=args.timeout,
             load_after=Path('/proc/loadavg').read_text(),
             completed_utc=time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())))
        # Do not promote separate not-yet-run/integration-gap entries to successful measurements.
        print(json.dumps(final['suites'], sort_keys=True))
        return int(any(r['suite'] in selected and r['status'] not in ('passed', 'unsupported') for r in final['cases']))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    planning = sub.add_parser('plan')
    planning.add_argument('--output', type=Path, required=True)
    execution = sub.add_parser('run')
    execution.add_argument('--workspace', type=Path, required=True)
    execution.add_argument('--output', type=Path, required=True)
    execution.add_argument('--nvme-dir', type=Path, required=True)
    execution.add_argument('--optane-dir', type=Path, required=True)
    execution.add_argument('--qualification', type=Path, required=True)
    execution.add_argument('--suites', default='gc-warmup,gc-moving-warmup,gc,gc-moving,cc,logging,offset,probes')
    execution.add_argument('--retry-failed', action='store_true')
    execution.add_argument('--timeout', type=float, default=900)
    reporting = sub.add_parser('status')
    reporting.add_argument('--output', type=Path, required=True)
    launch = sub.add_parser('exec-placed', help=argparse.SUPPRESS)
    launch.add_argument('--record', type=Path, required=True)
    launch.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    try:
        if args.action == 'exec-placed':
            command = args.command[1:] if args.command[:1] == ['--'] else args.command
            placed_exec(args.record, command)
            return 0
        if args.action == 'plan':
            with args.output.open('x') as stream:
                json.dump(campaign_plan(), stream, indent=2)
                stream.write('\n')
            print('42 GC builds; 168 base + 28 moving candidate cells; 5040 + 840 = 5880 measured GC trials; separate suites and gaps retained')
            return 0
        if args.action == 'status':
            campaign = json.loads((args.output / 'planned-cases.json').read_text())
            print(json.dumps(coverage(args.output, campaign)['suites'], indent=2))
            return 0
        return run(args)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f'all-components: {error}\n')


if __name__ == '__main__':
    raise SystemExit(main())
