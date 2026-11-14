#!/usr/bin/env python3
"""Matched frequency side experiment; run on the witness only after both suites.

Uses the final endpoint measure.py/validator/build/source inventory from the same
WASMTIME_READ_COST_{ROOT,CACHE,BUILD,SOURCES,DATA,CPU,NUMA_NODE} environment as
campaign-start. No SSH, build, governor changes or cache flushing. No JIT capture
in any condition; native --jit-perf true and warmup-calls=1 in every condition.

Required: --main-completion PATH (>=723), --snapshot-completion PATH (>=182).
--campaign-start defaults to CACHE/campaign-start.json and must record the same
DATA base under WASMTIME_READ_COST_DATA or data_base/data_root/data. --output
defaults to CACHE/frequency-v1 and must not exist. All failures are preserved.

Plan: 4 bare variants x fixed calls16/duration2000ms x no-perf/perf-stat x 3
repetitions = 48 serialized CPU14/mem0 cases. Orchestrator pins itself to CPU2.
Perf group: {cycles:u,ref-cycles:u,instructions:u}; require full availability and
100% running. cycles/ref-cycles is a heuristic, not a verified frequency in Hz.
"""
from __future__ import annotations

import argparse
import csv
import importlib.util
import json
import math
import os
from pathlib import Path
import shutil
import statistics
import sys
import time
import traceback

LABELS = ['offset-single-bare', 'table-single-bare', 'offset-mvcc-bare', 'table-mvcc-bare']
EVENTS = '{cycles:u,ref-cycles:u,instructions:u}'
METRICS = ['wall_ns_per_get', 'cycles_per_get', 'instructions_per_get', 'cycles_per_ref_cycle',
           'elapsed_ns', 'gets', 'transaction_calls', 'process_wall_seconds']


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def load_measure():
    root = Path(os.environ.get('WASMTIME_READ_COST_ROOT',
        '/home/shisoft/Dropbox/Code/Research/wasmtime/.worktrees/offset-read-cost-2026-11-13')).resolve()
    path = root / 'experiments/transaction-components/offset-read-cost/measure.py'
    sys.path.insert(0, str(path.parent))
    spec = importlib.util.spec_from_file_location('frequency_endpoint_measure', path)
    require(spec is not None and spec.loader is not None, 'cannot import endpoint runner')
    module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module)
    return module, path


def completion(m, path, minimum):
    data = m.load(path)
    require(data.get('ok') is True, 'prerequisite is not complete: ' + str(path))
    count = data.get('count', data.get('observations'))
    if count is None and isinstance(data.get('cases'), list):
        count = len(data['cases'])
    require(type(count) is int and count >= minimum,
            f'prerequisite {path} must establish at least {minimum} observations, got {count!r}')
    return {'path': str(path.resolve()), 'sha256': m.sha(path), 'count': count}


def recorded_data_base(document, actual):
    explicit = []; fallback = []
    def visit(value):
        if isinstance(value, dict):
            for key, child in value.items():
                if isinstance(child, str) and child.startswith('/'):
                    if key == 'WASMTIME_READ_COST_DATA': explicit.append(Path(child).resolve())
                    elif key in {'data_base', 'data_root', 'data', 'DATA'}: fallback.append(Path(child).resolve())
                visit(child)
        elif isinstance(value, list):
            for child in value: visit(child)
    visit(document)
    if explicit:
        require(all(path == actual for path in explicit), 'DATA differs from campaign-start environment')
        return {'method': 'campaign-start WASMTIME_READ_COST_DATA', 'paths': [str(p) for p in explicit]}
    require(any(path == actual or actual in path.parents for path in fallback),
            'campaign-start does not establish this DATA base; provide the original campaign-start JSON')
    return {'method': 'campaign-start data-base path ancestry', 'paths': [str(p) for p in fallback]}


def plan():
    result = []
    for repetition in range(1, 4):
        variants = LABELS if repetition % 2 else list(reversed(LABELS))
        for vi, variant in enumerate(variants):
            modes = ['fixed', 'duration'] if (repetition + vi) % 2 else ['duration', 'fixed']
            for mi, mode in enumerate(modes):
                instruments = [False, True] if (repetition + vi + mi) % 2 else [True, False]
                for perf_stat in instruments:
                    result.append({'variant': variant, 'mode': mode, 'perf_stat': perf_stat,
                                   'repetition': repetition})
    require(len(result) == 48, 'internal plan size')
    return result


def check_frozen(m, frozen):
    for path, digest in frozen['metadata_files'].items():
        require(m.sha(Path(path)) == digest, 'frozen metadata/script changed: ' + path)
    for name, digest in frozen['compiled_sources'].items():
        require(m.sha(m.R / name) == digest, 'compiled source changed: ' + name)


def describe(values):
    return {'n': len(values), 'median': statistics.median(values), 'min': min(values),
            'max': max(values), 'range': max(values) - min(values)}


def summarize(m, output, receipts):
    groups = {}
    observations = []
    for receipt in receipts:
        require(receipt.get('validated') is True, 'unvalidated receipt in summary')
        row = {**receipt['condition'], **receipt['derived'], 'receipt': receipt['relative_folder'] + '/receipt.json'}
        observations.append(row)
        key = (row['variant'], row['mode'], row['perf_stat'])
        groups.setdefault(key, []).append(row)
    rows = []
    for (variant, mode, perf_stat), values in sorted(groups.items()):
        rows.append({'variant': variant, 'mode': mode, 'perf_stat': perf_stat,
                     'timing_role': 'perf-observed' if perf_stat else 'uninstrumented',
                     'repetitions': sorted(v['repetition'] for v in values),
                     'metrics': {metric: describe([v[metric] for v in values if v.get(metric) is not None])
                                 for metric in METRICS if any(v.get(metric) is not None for v in values)}})
    summary = {'schema': 'frequency-optane-summary-v1', 'ok': len(receipts) == 48,
               'observations': len(receipts), 'groups': rows,
               'frequency_ratio_is_heuristic': True, 'reference_base_frequency_verified': False,
               'interpretation': ['No Hz/GHz is inferred from cycles/ref-cycles without a verified reference base.',
                   'No-perf and perf-stat groups are separate, with identical JIT map setting and no capture_jit.',
                   'Fixed and duration modes use actual native calls/gets, not a shared assumed denominator.',
                   'wall_ns_per_get is native read_elapsed_ns/gets, excluding seed/history/warmup/ready setup.',
                   'Perf control and native clock boundaries differ slightly; raw evidence retains both scopes.',
                   'Descriptive three-repeat medians/ranges, not confidence intervals; no additive attribution.']}
    m.save(output / 'summary.json', summary)
    with (output / 'observations.csv').open('w', newline='') as stream:
        fields = ['variant', 'mode', 'perf_stat', 'repetition', *METRICS, 'receipt']
        writer = csv.DictWriter(stream, fields, extrasaction='ignore'); writer.writeheader(); writer.writerows(observations)
    with (output / 'group-summary.csv').open('w', newline='') as stream:
        fields = ['variant', 'mode', 'perf_stat', 'metric', 'n', 'median', 'min', 'max', 'range']
        writer = csv.DictWriter(stream, fields); writer.writeheader()
        for group in rows:
            for metric, stats in group['metrics'].items():
                writer.writerow({**{k: group[k] for k in ['variant', 'mode', 'perf_stat']}, 'metric': metric, **stats})
    return summary


def run_case(m, output, condition, index, artifacts, frozen):
    check_frozen(m, frozen)
    label = condition['variant']; artifact = artifacts[label]; binary = Path(artifact['binary'])
    expected_sha = artifact['binary_sha256']; require(m.sha(binary) == expected_sha, 'binary hash mismatch')
    name = f"{index:04d}-{label}-{condition['mode']}-{'stat' if condition['perf_stat'] else 'uninst'}-r{condition['repetition']}"
    folder = output / 'cases' / name; folder.mkdir(parents=True, exist_ok=False)
    data = m.data_path(output, name); data.parent.mkdir(parents=True, exist_ok=True)
    require(not data.exists(), 'fresh case DATA path already exists: ' + str(data))
    ready = folder / 'ready.json'; go = folder / 'go'
    native = [str(binary), '--data-dir', str(data), '--case', 'scalar_precast', '--history', '64',
              '--parents', '16', '--phase', 'fresh', '--iterations', '65536', '--temperature', 'warm',
              '--warmup-calls', '1', '--jit-perf', 'true', '--ready-file', str(ready), '--go-file', str(go)]
    if condition['mode'] == 'fixed':
        native += ['--calls', '16']
    else:
        native += ['--duration-ms', '2000', '--batch-calls', '4']
    if condition['perf_stat']:
        ctl = folder / 'control.fifo'; ack = folder / 'ack.fifo'; os.mkfifo(ctl); os.mkfifo(ack)
        native += ['--perf-control', str(ctl), '--perf-ack', str(ack)]
        command = ['perf', 'stat', '-x', ';', '-o', str(folder / 'perf-stat.csv'), '-e', EVENTS,
                   '-D', '-1', '--control', f'fifo:{ctl},{ack}', '--', *m.placed(native)]
    else:
        command = m.placed(native)
    receipt = {'schema': 'frequency-optane-receipt-v1', 'kind': 'frequency', 'condition': condition,
               'relative_folder': str(folder.relative_to(output)), 'command': command,
               'binary_path': str(binary), 'binary_sha256_before': expected_sha,
               'requested_cpu': m.CPU, 'requested_numa_node': m.NUMA_NODE,
               'data_dir': str(data), 'jit_perf': True, 'capture_jit': False,
               'reference_base_frequency_verified': False, 'validated': False,
               'native_inputs': {'case': 'scalar_precast', 'history': 64, 'parents': 16, 'phase': 'fresh',
                                 'iterations': 65536, 'temperature': 'warm', 'warmup_calls': 1},
               'started': time.time(), 'before': m.host()}
    m.save(folder / 'receipt.json', receipt)
    started = time.monotonic()
    try:
        # Intentionally false for ALL four conditions; capture_jit is never called.
        code, actual = m.run_gated(command, folder, 'stdout', ready, go, jit=False)
        receipt.update(exit_code=code, placement=actual, actual_cpu_affinity=actual['cpu_affinity'])
        require(code == 0, 'native/perf process failed; inspect stdout.json and stderr.log')
        raw = m.load(folder / 'stdout.json')
        row = m.validate_native(raw, artifact['addressing'], artifact['visibility'],
                                'scalar_precast', 65536, 16 if condition['mode'] == 'fixed' else None)
        for key, expected in receipt['native_inputs'].items():
            require(type(raw['args'][key]) is type(expected) and raw['args'][key] == expected, 'native input mismatch: ' + key)
        require(raw['args']['jit_perf'] is True and raw['build']['observe'] is False, 'JIT/count setting mismatch')
        if condition['mode'] == 'duration':
            require(raw['args']['calls'] is None and raw['args']['duration_ms'] == 2000
                    and raw['args']['batch_calls'] == 4, 'duration setting mismatch')
        gets = row['gets']; require(type(gets) is int and gets == 65536 * row['calls'], 'actual get denominator mismatch')
        derived = {'elapsed_ns': row['elapsed_ns'], 'gets': gets, 'transaction_calls': row['calls'],
                   'wall_ns_per_get': row['elapsed_ns'] / gets, 'cycles_per_get': None,
                   'instructions_per_get': None, 'cycles_per_ref_cycle': None}
        if condition['perf_stat']:
            counters = m.stat_parse(folder / 'perf-stat.csv'); receipt['perf_stat'] = counters
            values = {}
            for event in ['cycles:u', 'ref-cycles:u', 'instructions:u']:
                require(event in counters, 'missing perf event ' + event)
                counter = counters[event]; value = counter['value']; runtime = counter['runtime']
                require(type(value) in (int, float) and math.isfinite(value) and value > 0, 'unavailable/invalid event ' + event)
                require(counter['pcnt_running'] == 100.0, 'perf multiplexing/unavailability for ' + event)
                require(type(runtime) in (int, float) and math.isfinite(runtime) and runtime > 0, 'missing runtime for ' + event)
                values[event] = value
            derived.update(cycles_per_get=values['cycles:u'] / gets,
                           instructions_per_get=values['instructions:u'] / gets,
                           cycles_per_ref_cycle=values['cycles:u'] / values['ref-cycles:u'])
            receipt['perf_stat_sha256'] = m.sha(folder / 'perf-stat.csv')
        receipt['driver'] = row; receipt['derived'] = derived
        receipt['binary_sha256_after'] = m.sha(binary)
        require(receipt['binary_sha256_after'] == expected_sha, 'binary changed during case')
        check_frozen(m, frozen)
        receipt['validated'] = True
    except BaseException as error:
        receipt['error'] = f'{type(error).__name__}: {error}'
        (folder / 'failure-traceback.log').write_text(traceback.format_exc())
        raise
    finally:
        receipt.update(finished=time.time(), process_wall_seconds=time.monotonic() - started,
                       after=m.host(), storage_provenance=m.storage_provenance(data),
                       binary_sha256_after=m.sha(binary))
        for filename, key in [('stdout.json', 'stdout_sha256'), ('stderr.log', 'stderr_sha256')]:
            if (folder / filename).exists(): receipt[key] = m.sha(folder / filename)
        if 'derived' in receipt:
            receipt['derived']['process_wall_seconds'] = receipt['process_wall_seconds']
        m.save(folder / 'receipt.json', receipt)
    # Retain proof before deleting only this script's freshly created case storage.
    if data.exists(): shutil.rmtree(data)
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--main-completion', type=Path, required=True)
    parser.add_argument('--snapshot-completion', type=Path, required=True)
    parser.add_argument('--campaign-start', type=Path)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args(); m, measure_path = load_measure()
    require(m.CPU == 14 and m.NUMA_NODE == 0, 'matched experiment requires CPU14/mem0')
    os.sched_setaffinity(0, {2}); require(os.sched_getaffinity(0) == {2}, 'orchestrator must run on CPU2')
    require(m.DATA is not None, 'WASMTIME_READ_COST_DATA must retain the original Optane DATA base')
    prerequisites = [completion(m, args.main_completion, 723), completion(m, args.snapshot_completion, 182)]
    start_path = (args.campaign_start or m.C / 'campaign-start.json').resolve()
    data_evidence = recorded_data_base(m.load(start_path), m.DATA)
    build = m.load(m.BUILD); require(build.get('complete') is True, 'final build manifest is incomplete')
    source_commit = os.environ.get('WASMTIME_READ_COST_SOURCE_COMMIT') or build.get('base_commit')
    require(isinstance(source_commit, str) and bool(source_commit), 'frozen source commit missing')
    artifacts = {a['label']: a for a in build['artifacts']}
    for label in LABELS:
        require(label in artifacts, 'missing final bare variant ' + label)
        require(m.sha(Path(artifacts[label]['binary'])) == artifacts[label]['binary_sha256'], 'frozen binary mismatch ' + label)
    sources_path = Path(os.environ.get('WASMTIME_READ_COST_SOURCES',
                        build.get('sources_path', str(m.BUILD.parent / 'sources.json')))).resolve()
    sources = {n: digest for n, digest in m.load(sources_path).items() if Path(n).suffix not in {'.py', '.md'}}
    require(bool(sources), 'empty compiled source inventory')
    metadata = {str(path.resolve()): m.sha(path) for path in
                [m.BUILD, sources_path, measure_path, m.D / 'validate.py', Path(__file__), start_path,
                 args.main_completion, args.snapshot_completion]}
    frozen = {'metadata_files': metadata, 'compiled_sources': sources}; check_frozen(m, frozen)
    output = (args.output or m.C / 'frequency-v1').resolve(); output.mkdir(parents=True, exist_ok=False)
    for source, name in [(Path(__file__), 'frequency_optane.py'), (measure_path, 'measure.py'),
                         (m.D / 'validate.py', 'validate.py'), (m.BUILD, 'build.json'),
                         (sources_path, 'sources.json'), (start_path, 'campaign-start.json')]:
        shutil.copyfile(source, output / name)
    conditions = plan(); completed = []; receipts = []; started = time.time()
    provenance = {'schema': 'frequency-optane-inputs-v1', 'build_path': str(m.BUILD),
                  'source_commit': source_commit,
                  'metadata_sha256': metadata, 'prerequisites': prerequisites, 'data_base': str(m.DATA),
                  'campaign_start_data_match': data_evidence, 'native_cpu': 14, 'numa_node': 0, 'orchestrator_cpu': 2,
                  'binary_sha256': {label: artifacts[label]['binary_sha256'] for label in LABELS},
                  'jit_perf_all_cases': True, 'capture_jit_all_cases': False,
                  'frequency_ratio_is_heuristic': True, 'reference_base_frequency_verified': False}
    m.save(output / 'inputs.json', provenance); m.save(output / 'plan.json', {'cases': conditions})
    result = {'schema': 'frequency-optane-completion-v1', 'ok': False, 'cases': completed,
              'count': 0, 'expected_count': 48, 'started': started, 'inputs_sha256': m.sha(output / 'inputs.json')}
    try:
        for index, condition in enumerate(conditions, 1):
            receipt = run_case(m, output, condition, index, artifacts, frozen)
            receipts.append(receipt); completed.append(receipt['relative_folder']); result['count'] = len(completed)
            m.save(output / 'progress.json', {'completed': len(completed), 'cases': completed})
            print(json.dumps({'completed': index, 'total': 48, 'condition': condition, 'derived': receipt['derived']}), flush=True)
        check_frozen(m, frozen)
        for label in LABELS:
            require(m.sha(Path(artifacts[label]['binary'])) == provenance['binary_sha256'][label], 'final binary hash changed')
        summary = summarize(m, output, receipts); require(summary['ok'], 'incomplete matched summary')
        result.update(ok=True, source_and_binary_hashes_rechecked=True,
                      summary_sha256=m.sha(output / 'summary.json'))
    except BaseException as error:
        result['error'] = f'{type(error).__name__}: {error}'
        (output / 'failure-traceback.log').write_text(traceback.format_exc())
        raise
    finally:
        result['finished'] = time.time(); m.save(output / 'completion.json', result)
    print(json.dumps({'ok': True, 'count': len(completed), 'output': str(output)}), flush=True)


if __name__ == '__main__':
    main()
