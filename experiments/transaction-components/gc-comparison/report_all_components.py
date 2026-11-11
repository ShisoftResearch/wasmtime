#!/usr/bin/env python3
"""Offline, evidence-checked all-component report; never builds or runs workloads.

Example (run only after copying or mapping every referenced artifact):
  python3 report_all_components.py --campaign /results/all-components \
    --build /workspace/build.json --freeze /workspace/source-freeze.json \
    --output /results/report-v1 --baseline ./remote-results \
    --baseline-inputs ./baseline-build-inputs.json

--path-map /remote/prefix=/local/archive maps archived absolute paths. Binary
rehashing is required. Run on the benchmark host, or archive and map the
executables along with the raw evidence. No native subprocess,
SSH, source modification, implicit calibration/warmup inclusion or overwrite.
"""
import argparse
from collections import Counter, defaultdict
import csv
import hashlib
import json
import math
import os
from pathlib import Path
import re
import statistics
import sys
from urllib.parse import quote

import remote_all_components as contracts

HERE = Path(__file__).resolve().parent
GC_SUITES = ('gc', 'gc-moving')
WARMUPS = ('gc-warmup', 'gc-moving-warmup')
GC_KEYS = ('suite', 'profile_id', 'cc', 'visibility', 'addressing', 'moving_profile',
           'media', 'collector', 'shape', 'nodes', 'scheduling', 'mode')
CC_KEYS = ('suite', 'profile_id', 'policy', 'cc', 'visibility', 'media', 'workload', 'workers')
LOG_KEYS = ('suite', 'media', 'phase', 'logging', 'object_table')
PAUSE_METRICS = ('gc.wall_interval_ns', 'gc.api_time_sum_ns', 'gc.first_public_call_ns',
                 'gc.max_public_call_ns', 'gc.application_unavailable_windows.max_ns',
                 'gc.application_unavailable_windows.total_ns', 'gc_plus_all_transactions_wall_ns')
BASELINE_PHASES = ('matrix', 'full')
REPS = (1, 2, 3)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), allow_nan=False).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_json(path):
    return json.loads(Path(path).read_text())


def scalar(value):
    return type(value) in (int, float) and math.isfinite(value)


def flatten(value, prefix=''):
    """Keep every raw leaf, including null, booleans and descriptive scopes."""
    result = {}
    if isinstance(value, dict):
        for key, child in value.items():
            result.update(flatten(child, prefix + ('.' if prefix else '') + key))
    else:
        if type(value) is float:
            require(math.isfinite(value), 'nonfinite metric: ' + prefix)
        result[prefix] = json.dumps(value, sort_keys=True) if isinstance(value, list) else value
    return result


class Evidence:
    def __init__(self, mappings=()):
        self.mappings = sorted(((str(Path(a)), Path(b)) for a, b in mappings),
                               key=lambda item: len(item[0]), reverse=True)
        self.cache = {}

    def resolve(self, value, relative):
        path = Path(value)
        if not path.is_absolute():
            return (relative / path).resolve()
        for source, destination in self.mappings:
            try:
                suffix = path.relative_to(source)
            except ValueError:
                continue
            return (destination / suffix).resolve()
        return path

    def bytes(self, reference, relative):
        path = self.resolve(reference['path'], relative)
        data = path.read_bytes()
        require(sha(data) == reference['sha256'], 'artifact hash mismatch: ' + str(path))
        return data

    def binary(self, reference, relative):
        path = self.resolve(reference['path'], relative)
        require(path.is_file(), 'binary unavailable for rehash: ' + str(path))
        stat = path.stat()
        key = (str(path), stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns)
        if key not in self.cache:
            h = hashlib.sha256()
            with path.open('rb') as stream:
                for block in iter(lambda: stream.read(1024 * 1024), b''):
                    h.update(block)
            self.cache[key] = h.hexdigest()
        require(self.cache[key] == reference['sha256'], 'binary hash mismatch: ' + str(path))
        return 'rehashed'


def job_artifact(build, case):
    matches = [a for job in build['jobs'] if job['id'] == case['job'] and job['status'] == 'built'
               for a in job['artifacts'] if a['target'] == case['target']]
    require(len(matches) == 1, f"missing/ambiguous built artifact: {case['job']}/{case['target']}")
    return matches[0]


def validate_attempt(row, case, build, evidence, directory):
    require(row['case_id'] == case['id'], 'attempt case identity mismatch')
    require(row['status'] in ('passed', 'unsupported'), 'attempt is not successful')
    require('contract' in case, 'planned exclusion cannot acquire timing evidence')
    require(row['binary'] == job_artifact(build, case), 'attempt/build binary binding mismatch')
    binary_check = evidence.binary(row['binary'], directory)
    raw = row['raw']
    require(raw and all(r['exit_code'] == 0 and r['timed_out'] is False for r in raw),
            'unsuccessful terminal process')
    require(row['placement'] == case['placement'], 'requested placement mismatch')
    texts = []
    for item in raw:
        stdout = evidence.bytes(item['stdout'], directory).decode()
        evidence.bytes(item['stderr'], directory)
        placed = json.loads(evidence.bytes(item['placement'], directory))
        require(placed == item['placement']['observed'], 'placement record mismatch')
        contracts.validate_placement(placed, case)
        texts.append(stdout)
    status, result = 'passed', None
    contract = case['contract']
    if contract == 'gc':
        require(len(raw) == 1 and raw[0]['label'] == 'main', 'GC process count mismatch')
        result = contracts.validate_gc(json.loads(texts[0]), case, Path(row['environment']['TMPDIR']).parent)
    elif contract == 'cc':
        require(len(raw) == 1 and raw[0]['label'] == 'main', 'CC process count mismatch')
        contracts.validate_tests(texts[0])
        records = [json.loads(line) for line in evidence.bytes(row['driver_jsonl'], directory).decode().splitlines()]
        status, result = contracts.validate_cc(records, case)
    elif contract == 'logging':
        require([r['label'] for r in raw] == ['main', 'recovery-zero', 'recovery-redo', 'recovery-undo'],
                'logging process/inspection coverage mismatch')
        result = contracts.validate_logging(texts[0])
        for text in texts[1:]:
            require('values=[92, 208]' in text and 'object-table=indexed' in text,
                    'logging two-record recovery oracle mismatch')
        for process in raw:
            require(scalar(process['wall_seconds']) and process['wall_seconds'] >= 0, 'invalid logging process duration')
    elif contract == 'offset':
        require(len(raw) == 1, 'offset process count mismatch')
        result = contracts.validate_offset(texts[0], case)
    elif contract == 'tests':
        require(len(raw) == 1, 'qualification process count mismatch')
        contracts.validate_tests(texts[0])
    else:
        raise ValueError('unknown raw contract: ' + str(contract))
    if result is not None:
        require(row['result'] == result, 'terminal result differs from raw evidence')
        flatten(result)  # reject nonfinite extra metrics before any summary
    require(row['status'] == status, 'terminal outcome differs from raw contract')
    return binary_check


def profile_fields(case):
    profile = case.get('profile', {})
    return dict(profile_id=profile.get('id', ''), cc=profile.get('cc', ''),
                visibility=profile.get('visibility', ''), addressing=profile.get('addressing', ''),
                moving_profile=profile.get('moving_offsets', False),
                profile_features=json.dumps(profile.get('features', [])))


def case_fields(case):
    fields = dict(case_id=case['id'], suite=case['suite'], media=case.get('media', ''), **profile_fields(case))
    for key in ('collector', 'policy', 'workers', 'repetition'):
        fields[key] = case.get(key, '')
    workload = case.get('workload')
    if isinstance(workload, dict):
        fields.update({key: workload[key] for key in ('shape', 'nodes', 'scheduling', 'mode')})
    elif workload is not None:
        fields['workload'] = workload
    return fields


def gather(campaign_dir, campaign, build, evidence):
    """Inspect ALL attempts; only the latest attempt can supply timing evidence."""
    coverage, attempts, selected, problems = [], [], {}, []
    identities = [case['id'] for case in campaign['cases']]
    require(len(identities) == len(set(identities)), 'duplicate planned case ID')
    require(all(Path(identity).name == identity and identity not in ('.', '..') for identity in identities),
            'invalid planned case path')
    for case in campaign['cases']:
        directories = contracts.attempts_for(campaign_dir, case)
        current = dict(case_fields(case), latest_status=case['status'], selected_status='',
                       selected_attempt='', attempts=len(directories), verified_attempts=0,
                       rejected_attempts=0, warmup=case['suite'] in WARMUPS,
                       timing_eligible=False, reasons='; '.join(case.get('reasons', [])))
        for directory in directories:
            item = dict(case_id=case['id'], suite=case['suite'], attempt=directory.name,
                        result_path=str(directory / 'result.json'), status='interrupted', verified=False,
                        selected=False, error='', binary_verification='')
            try:
                path = directory / 'result.json'
                if not path.exists():
                    item['error'] = 'no terminal result; interrupted or still running'
                else:
                    row = read_json(path)
                    item['status'] = row['status']
                    item['result_sha256'] = sha(path.read_bytes())
                    item['error'] = row.get('error', '')
                    require(row['case_id'] == case['id'], 'attempt case identity mismatch')
                    require(row['status'] in ('passed', 'unsupported', 'failed'), 'unknown terminal status')
                    if row['status'] in ('passed', 'unsupported'):
                        item['binary_verification'] = validate_attempt(row, case, build, evidence, directory)
                        item['verified'] = True
                        current['verified_attempts'] += 1
                        # Never resurrect historical successes after a failed
                        # retry, running/interrupted attempt or rejected result.
                        if row['status'] == 'passed' and directory == directories[-1]:
                            selected[case['id']] = (case, row, directory, dict(item))
            except (OSError, ValueError, KeyError, TypeError, OverflowError) as error:
                item['error'] = 'evidence rejected: ' + str(error)
                item['evidence_rejected'] = True
                current['rejected_attempts'] += 1
            current['latest_recorded_status'] = item['status']
            current['latest_status'] = 'evidence-rejected' if item.get('evidence_rejected') else item['status']
            current['latest_attempt'] = directory.name
            current['latest_error'] = item['error']
            attempts.append(item)
        if case['id'] in selected:
            chosen = selected[case['id']][3]
            current.update(selected_status='passed', selected_attempt=chosen['attempt'],
                           binary_verification=chosen['binary_verification'],
                           timing_eligible=case['suite'] in (*GC_SUITES, 'cc') or
                           (case['suite'] == 'logging' and case.get('contract') == 'logging'))
        if current['warmup']:
            current['timing_eligible'] = False
        coverage.append(current)
    chosen = {c['case_id']: c['selected_attempt'] for c in coverage}
    for item in attempts:
        item['selected'] = item['attempt'] == chosen[item['case_id']]
    attempt_root = campaign_dir / 'attempts'
    if attempt_root.exists():
        for directory in sorted(attempt_root.iterdir()):
            if directory.is_dir() and directory.name not in identities:
                problems.append('unplanned attempt directory (excluded): ' + str(directory))
    return coverage, attempts, selected, problems


def numeric_stats(rows, keys, planned):
    """Every planned group remains visible, including zero or partial samples."""
    groups = defaultdict(list)
    plans = defaultdict(list)
    for row in planned:
        plans[tuple(row.get(k, '') for k in keys)].append(row)
    for row in rows:
        groups[tuple(row.get(k, '') for k in keys)].append(row)
    result = []
    metrics = sorted({key for row in rows for key, value in row.items()
                      if scalar(value) or value is None
                      if key not in (*keys, 'repetition') and not key.startswith(('parameters.', 'outputs.'))})
    for identity in sorted(plans, key=lambda x: tuple(str(v) for v in x)):
        samples = groups.get(identity, [])
        repetitions = [row['repetition'] for row in samples]
        require(all(type(r) is int and r in REPS for r in repetitions), 'invalid measured repetition')
        require(len(repetitions) == len(set(repetitions)), 'duplicate measured repetition in one cell')
        expected = sorted({row['repetition'] for row in plans[identity]})
        row = dict(zip(keys, identity), repetitions=len(samples), expected_repetitions=json.dumps(expected),
                   observed_repetitions=json.dumps(sorted(repetitions)),
                   missing_repetitions=json.dumps(sorted(set(expected) - set(repetitions))),
                   complete_three_repetitions=sorted(repetitions) == list(REPS))
        for metric in metrics:
            values = [sample[metric] for sample in samples if scalar(sample.get(metric))]
            row[metric + '.n'] = len(values)
            row[metric + '.missing'] = len(samples) - len(values)
            row[metric + '.median'] = statistics.median(values) if values else None
            row[metric + '.min'] = min(values) if values else None
            row[metric + '.max'] = max(values) if values else None
        result.append(row)
    return result


def tables(campaign, selected, provenance):
    gc, cc, logging, recovery, qualifications = [], [], [], [], []
    gc_plan, cc_plan, log_plan = [], [], []
    for case in campaign['cases']:
        fields = case_fields(case)
        if case['suite'] in GC_SUITES:
            gc_plan.append(fields)
        elif case['suite'] == 'cc':
            cc_plan.append(fields)
        elif case['suite'] == 'logging' and case.get('contract') == 'logging':
            for phase in ('commit', 'lookup', 'abort'):
                for policy in ('zero', 'redo', 'undo'):
                    log_plan.append(dict(fields, phase=phase, logging=policy, object_table='indexed'))
        if case['id'] not in selected or case['suite'] in WARMUPS:
            continue
        _, terminal, directory, attempt = selected[case['id']]
        common = dict(fields, **provenance, attempt=directory.name, result_path=str(directory / 'result.json'),
                      result_sha256=attempt['result_sha256'], binary_sha256=terminal['binary']['sha256'],
                      binary_path=terminal['binary']['path'], binary_verification=attempt['binary_verification'])
        if case['suite'] in GC_SUITES:
            gc.append(dict(common, **flatten(terminal['result'])))
        elif case['suite'] == 'cc':
            driver, cell, _ = terminal['result']
            require(cell['record_type'] == 'cell', 'unsupported CC cell became timing')
            cc.append(dict(common, gc_policy_mode=driver['gc_policy_mode'],
                           **flatten(cell['metrics'], 'metrics')))
        elif case['suite'] == 'logging' and case.get('contract') == 'logging':
            for item in terminal['result']:
                counters = {k: (int(v) if k not in ('phase', 'logging', 'object_table') else v)
                            for k, v in item.items()}
                elapsed, operations = counters['elapsed_ns'], counters['operations']
                logging.append(dict(common, **counters,
                                    operations_per_second=operations * 1e9 / elapsed if elapsed else None))
            for process in terminal['raw'][1:]:
                recovery.append(dict(common, logging=process['label'].removeprefix('recovery-'),
                                     process_wall_seconds=process['wall_seconds'],
                                     scope='whole inspect process: startup/open/graph validation/printing'))
        else:
            qualifications.append(dict(common, contract=case.get('contract'),
                                       tests_json=json.dumps(terminal.get('test_counts', [])),
                                       result_json=json.dumps(terminal.get('result', {}), sort_keys=True)))
    return dict(gc=gc, cc=cc, logging=logging, logging_recovery=recovery, qualification=qualifications,
                gc_summary=numeric_stats(gc, GC_KEYS, gc_plan),
                cc_summary=numeric_stats(cc, CC_KEYS, cc_plan),
                logging_summary=numeric_stats(logging, LOG_KEYS, log_plan))


def load_campaign(directory, build_path, freeze_path, evidence):
    campaign = read_json(directory / 'planned-cases.json')
    identity = read_json(directory / 'identity.json')
    build = read_json(build_path)
    frozen = read_json(freeze_path)
    host = read_json(directory / 'host.json')
    require(campaign['schema_version'] == 1 and build['schema_version'] == 1, 'unsupported campaign/build schema')
    require(identity['campaign_sha256'] == sha(canonical(campaign)), 'planned campaign hash mismatch')
    require(identity['build_sha256'] == sha(build_path.read_bytes()), 'build manifest hash mismatch')
    require(identity['source_freeze_sha256'] == build['source_freeze_sha256'] == sha(freeze_path.read_bytes()),
            'source freeze binding mismatch')
    require(identity['runner_sha256'] == sha((HERE / 'remote_all_components.py').read_bytes()),
            'report validator differs from frozen campaign runner')
    require(identity['helper_sha256'] == sha((HERE / 'all_components_build.py').read_bytes()),
            'report build helper differs from frozen campaign helper')
    require(build.get('source_verified_after_build') is True and build['status'] in ('built', 'build-failures'),
            'source was not verified after build')
    for name in ('wasmtime', 'wasm_tools'):
        require(frozen[name]['tree_sha256'] == sha(canonical(frozen[name]['files'])), 'frozen source inventory mismatch: ' + name)
    gates = identity['qualification']
    require(gates['source_freeze_sha256'] == identity['source_freeze_sha256'], 'qualification source mismatch')
    for name in ('final_gc', 'pmem_debug'):
        gate = gates[name]
        require(gate['status'] == 'passed' and gate['evidence'], 'missing pre-campaign qualification: ' + name)
        for reference in gate['evidence']:
            evidence.bytes(reference, directory)
    return campaign, identity, build, frozen, host


def revision_matches(first, second):
    return (isinstance(first, str) and isinstance(second, str) and min(len(first), len(second)) >= 7
            and re.fullmatch('[0-9a-f]+', first) is not None and re.fullmatch('[0-9a-f]+', second) is not None
            and (first.startswith(second) or second.startswith(first)))


def baseline_rows(root, inputs_path, evidence):
    """Only the frozen matrix/full baseline: never calibrate or either warmup."""
    inputs = read_json(inputs_path)
    rows, exclusions = [], []
    for phase in BASELINE_PHASES:
        directory = root / phase
        if not directory.exists():
            exclusions.append(dict(phase=phase, error='baseline phase not present')); continue
        metadata = read_json(directory / 'metadata.json')
        planned = read_json(directory / 'planned-cases.json')
        results = read_json(directory / 'results.json')
        for result in results:
            try:
                require(revision_matches(metadata['runtime_commit'], inputs['runtime_commit']), 'baseline runtime revision mismatch')
                require(metadata['phase'] == phase and metadata['log_blocks'] == 4096, 'baseline phase/recipe mismatch')
                require(metadata['driver_source_sha256'] == inputs['driver_files']['src/main.rs'], 'baseline driver source mismatch')
                index = result['index']
                require(type(index) is int and 0 <= index < len(planned), 'invalid baseline case index')
                spec = planned[index]
                profile, shape, nodes, scheduling, mode, collector, repetition = spec
                require(profile in ('table', 'offset', 'table-mvcc', 'offset-mvcc'), 'unexpected baseline build')
                require(scheduling == ('natural' if phase == 'matrix' else 'full'), 'baseline scheduling mismatch')
                require(repetition in REPS and type(repetition) is int, 'baseline repetition mismatch')
                stem = f'{index:04d}-{profile}-{shape}-{nodes}-{mode}-{collector}-t{repetition}'
                stdout = evidence.bytes(dict(path=stem + '.stdout', sha256=result['stdout_sha256']), directory)
                evidence.bytes(dict(path=stem + '.stderr', sha256=result['stderr_sha256']), directory)
                require(result['exit_code'] == 0 and json.loads(stdout) == result['result'], 'baseline terminal/raw mismatch')
                raw = result['result']; p = raw['parameters']
                wanted = 64 if mode == 'mutating' else 0
                for key, expected in dict(shape=shape, nodes_argument=nodes, scheduling=scheduling, mode=mode,
                                          collector=collector, trial=repetition, log_blocks=4096,
                                          offsets=profile.startswith('offset'), mvcc=profile.endswith('-mvcc')).items():
                    require(type(p[key]) is type(expected) and p[key] == expected, 'baseline parameter mismatch: ' + key)
                require(raw['outputs']['before'] == contracts.graph_oracle(dict(shape=shape, nodes=nodes), 0), 'baseline initial graph oracle mismatch')
                for name in ('after', 'reopened', 'expected_final'):
                    require(raw['outputs'][name] == contracts.graph_oracle(dict(shape=shape, nodes=nodes), wanted), 'baseline graph oracle mismatch')
                tx = raw['transactions']; require(tx['requested_commits'] == tx['performed_commits'] == wanted
                    and tx['commits_argument'] == 64 and tx['during_gc'] + tx['after_gc'] == wanted, 'baseline matched work mismatch')
                command = result['command']; require(command[:3] == ['numactl', '--physcpubind=0-7', '--membind=0'], 'baseline placement request mismatch')
                binary_check = evidence.binary(dict(path=command[3], sha256=metadata['binaries'][profile]), directory)
                mount = metadata['mount']; require(mount['exit_code'] == 0, 'baseline mount query failed')
                fs = mount['stdout']; uuids = re.findall(r'\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b', fs)
                require(len(uuids) == 1 and 'xfs' in fs and 'dax=always' in fs, 'baseline Optane filesystem identity missing')
                row = dict(suite='baseline', profile_id=profile, cc='lockbased', visibility='mvcc' if p['mvcc'] else 'single-version',
                           addressing='offset' if p['offsets'] else 'table', moving_profile=False, media='file-optane',
                           collector=collector, shape=shape, nodes=nodes, scheduling=scheduling, mode=mode,
                           repetition=repetition, source_revision=metadata['runtime_commit'],
                           binary_sha256=metadata['binaries'][profile], binary_verification=binary_check,
                           filesystem_uuid=uuids[0], result_path=str(directory / 'results.json'),
                           stdout_path=str(directory / (stem + '.stdout')), metadata_path=str(directory / 'metadata.json'),
                           driver_source_sha256=metadata['driver_source_sha256'], **flatten(raw))
                # Freeze all scheduling/fixture knobs rather than comparing
                # solely nodes/shape while silently changing the amount of work.
                row['recipe'] = json.dumps({k: v for k, v in p.items() if k not in
                    ('collector', 'shape', 'nodes_argument', 'scheduling', 'mode', 'trial', 'data_dir', 'offsets', 'mvcc')}, sort_keys=True)
                rows.append(row)
            except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
                exclusions.append(dict(phase=phase, index=result.get('index'), error=str(error)))
    return rows, exclusions


def baseline_comparisons(baseline, final_rows, identity):
    key_names = ('addressing', 'visibility', 'media', 'collector', 'shape', 'nodes', 'scheduling', 'mode')
    before = defaultdict(list); after = defaultdict(list)
    for row in baseline:
        before[tuple(row[k] for k in key_names)].append(row)
    for row in final_rows:
        if row['cc'] == 'lockbased' and row['moving_profile'] is False and row['suite'] == 'gc':
            after[tuple(row[k] for k in key_names)].append(row)
    comparisons = []
    fs_uuid = identity['stores']['file-optane']['mount'].get('uuid')
    ignored_recipe = {'moving_offsets', 'collector_supports_moving_objects'}  # new capability reporting only
    for key in sorted(before, key=lambda x: tuple(str(v) for v in x)):
        old, new = before[key], after.get(key, [])
        row = dict(zip(key_names, key), baseline_samples=len(old), final_samples=len(new), status='not-comparable')
        try:
            require(sorted(r['repetition'] for r in old) == sorted(r['repetition'] for r in new) == list(REPS), 'both cells need exactly repetitions 1,2,3')
            require(all(r['filesystem_uuid'] == fs_uuid for r in old), 'Optane filesystem UUID differs')
            recipes = {r['recipe'] for r in old}; require(len(recipes) == 1, 'baseline recipes differ')
            recipe = json.loads(next(iter(recipes)))
            for current in new:
                p = {k.removeprefix('parameters.'): v for k, v in current.items() if k.startswith('parameters.')}
                final_recipe = {k: v for k, v in p.items() if k not in ignored_recipe | set(('collector', 'shape', 'nodes_argument', 'scheduling', 'mode', 'trial', 'data_dir', 'offsets', 'mvcc'))}
                require(final_recipe == recipe, 'baseline/final fixture or scheduling recipe differs')
            row.update(status='matched', baseline_revision=old[0]['source_revision'], final_revision=new[0]['source_revision'])
            for metric in PAUSE_METRICS:
                a = [r.get(metric) for r in old]; b = [r.get(metric) for r in new]
                require(all(scalar(v) for v in a + b), 'comparison metric missing: ' + metric)
                for prefix, values in [('baseline', a), ('final', b)]:
                    row[metric + '.' + prefix + '.median'] = statistics.median(values)
                    row[metric + '.' + prefix + '.min'] = min(values)
                    row[metric + '.' + prefix + '.max'] = max(values)
                row[metric + '.final_over_baseline'] = statistics.median(b) / statistics.median(a) if statistics.median(a) else None
        except ValueError as error:
            row['reason'] = str(error)
        comparisons.append(row)
    return comparisons


def moving_rows(campaign, build, coverage, gc):
    rows = []
    for profile in campaign['native_gc_profiles']:
        if not profile['moving_offsets']:
            continue
        cases = [c for c in coverage if c['profile_id'] == profile['id'] and c['suite'] == 'gc-moving']
        measured = [r for r in gc if r['profile_id'] == profile['id'] and r['suite'] == 'gc-moving']
        jobs = [j for j in build['jobs'] if j['id'] == 'gc-' + profile['id']]
        copied = [r['gc.counters.copied_objects'] for r in measured]
        rows.append(dict(profile_id=profile['id'], cc=profile['cc'], visibility=profile['visibility'],
                         addressing=profile['addressing'], build_status=jobs[0]['status'] if jobs else 'not-built',
                         measured_trials=len(measured), planned_trials=len(cases),
                         latest_status_counts=json.dumps(dict(Counter(c['latest_status'] for c in cases)), sort_keys=True),
                         copied_objects_min=min(copied) if copied else None,
                         copied_objects_max=max(copied) if copied else None,
                         copied_objects_sum=sum(copied) if copied else None))
    return rows


def write_csv(path, rows, first=()):
    fields = list(first) + sorted({key for row in rows for key in row} - set(first))
    if not fields:
        fields = ['status']
    with path.open('x', newline='') as stream:
        writer = csv.DictWriter(stream, fieldnames=fields)
        writer.writeheader(); writer.writerows(rows)


def md(value):
    if value is None or value == '':
        return '—'
    return str(value).replace('|', '\\|').replace('\n', ' ')


def markdown_table(headers, rows):
    return ['| ' + ' | '.join(headers) + ' |', '| ' + ' | '.join('---' for _ in headers) + ' |',
            *['| ' + ' | '.join(md(v) for v in row) + ' |' for row in rows]]


def link(path, output):
    relative = os.path.relpath(path, output)
    return '[' + md(Path(path).name) + '](' + quote(relative, safe='/.:_-') + ')'


def render_report(output, campaign, identity, build, frozen, tables_, coverage, attempts, problems, moving, comparisons, inputs):
    counts = defaultdict(Counter)
    for case in coverage:
        counts[case['suite']][case['latest_status']] += 1
    lines = ['# All-component comparison', '',
             'This report separates verified timing samples from the latest coverage outcome. '
             'Only a passed, independently verified latest attempt per case contributes a sample. '
             'All failed, interrupted, unsupported and rejected attempts remain in [attempts.csv](attempts.csv) '
             'and [coverage.csv](coverage.csv). Both GC warmup suites and calibration are excluded.', '',
             '## Coverage', '']
    statuses = sorted({s for counts_ in counts.values() for s in counts_})
    lines += markdown_table(['Suite', *statuses, 'Verified selected passes'],
        [[suite, *[counts[suite].get(s, 0) for s in statuses],
          sum(c['suite'] == suite and c['selected_status'] == 'passed' for c in coverage)] for suite in sorted(counts)])
    lines += ['', f"Rejected evidence attempts: {sum(a.get('evidence_rejected', False) for a in attempts)}. "
              f"Selected measured GC trials: {len(tables_['gc'])}; CC cells: {len(tables_['cc'])}; "
              f"standalone logging CSV rows: {len(tables_['logging'])}.", '',
              'A later failed, interrupted or rejected attempt prevents older successful timings from being selected. '
              'Empty cells and partial repetition sets stay visible in the summary CSVs; missing metrics are blank, not zero.', '',
              '## Native GC', '',
              'All raw scalar fields, component identities, counters, source/binary provenance and evidence paths are in '
              '[gc.csv](gc.csv). [gc-summary.csv](gc-summary.csv) reports observed repetitions and median/min/max '
              'with a non-null sample count for each metric. Complete comparisons require repetitions 1, 2 and 3.', '',
              'GC wall time is not matched application work: interleaved commit counts can differ. '
              'Use `gc_plus_all_transactions_wall_ns` for the fixed complete workload, and compare maximum public call '
              'with both maximum and total application-unavailable windows. Consecutive small calls can keep admission closed. '
              'Process CPU/RSS/HWM include driver/application work or prior setup and are not exclusive GC peak measurements.', '',
              'All timings in CSV retain their raw units (native durations are nanoseconds). No absent counter is imputed. '
              'Logical metadata/copy/write counters do not measure physical media traffic or endurance.', '']
    complete = [r for r in tables_['gc_summary'] if r['complete_three_repetitions']]
    lines += [f"GC groups with all three verified repetitions: {len(complete)} / {len(tables_['gc_summary'])}.", '']
    sample = [r for r in complete if r['mode'] == 'mutating' and r['scheduling'] == 'natural'
              and ((r['shape'] == 'alias' and r['nodes'] == 32768) or (r['shape'] == 'distinct' and r['nodes'] == 4096))]
    if sample:
        lines += markdown_table(['Profile', 'Media', 'Collector', 'Graph', 'Matched median ms', 'Max-call median ms', 'Closed-window median ms'],
            [[r['profile_id'], r['media'], r['collector'], f"{r['shape']}/{r['nodes']}",
              *[(r.get(k + '.median') / 1e6 if scalar(r.get(k + '.median')) else None) for k in
                ('gc_plus_all_transactions_wall_ns', 'gc.max_public_call_ns', 'gc.application_unavailable_windows.max_ns')]] for r in sample])
    else:
        lines += ['No complete largest-shape natural/mutating cells are available yet.']
    lines += ['', '## Moving offsets', '',
              'The fourteen moving-offset profiles are listed explicitly in [moving-profiles.csv](moving-profiles.csv). '
              'The feature flag states capability; only measured `copied_objects`/`copied_record_bytes` counters report copying. '
              'A flag does not prove movement, and no samples is different from a measured zero. '
              'Reference/nonmoving and unavailable Parallel combinations remain explicit coverage exclusions.', '']
    lines += markdown_table(['Profile', 'Build', 'Verified trials / planned', 'Actual copied objects min / max / sum'],
        [[r['profile_id'], r['build_status'], f"{r['measured_trials']}/{r['planned_trials']}",
          ' / '.join(md(r[k]) for k in ('copied_objects_min', 'copied_objects_max', 'copied_objects_sum'))] for r in moving])
    lines += ['', '## Concurrency control', '',
              '[cc.csv](cc.csv) preserves measured throughput, effective duration, attempts/commits, conflict aborts, retries, '
              'latency percentiles, fairness, version retention and GC policy. [cc-summary.csv](cc-summary.csv) keeps '
              'each policy/visibility/media/workload/worker-count cell separate. Anomalous conflicts are retained as evidence. '
              'Skipped worker counts remain unsupported coverage; they are not zero-throughput samples. '
              'This multi-worker suite is separate from the native GC driver’s single interleaved host mutator.', '',
              '## Standalone logging', '',
              '[logging.csv](logging.csv) contains nine rows per verified comparison (commit/lookup/abort × Zero/Redo/Undo); '
              '[logging-summary.csv](logging-summary.csv) keeps three repetitions per row. The fixed two-record fixture '
              'uses 8 commits, 100 lookups and 1 abort, with exact reopened values `[92, 208]`. '
              'It is not comparable to native arbitrary-graph GC throughput. [logging-recovery.csv](logging-recovery.csv) '
              'reports the entire inspect process wall time, including startup/open/graph checks/printing; '
              'it is not internal recovery latency.', '',
              '## Addressing and probes', '',
              '[qualification.csv](qualification.csv) links standalone relocation, logging crash and auxiliary probe test evidence. '
              'Stable-name table relocation and offset rewriting retain their own counters/oracles. '
              'Naming/resolver/encoding probes characterize standalone models, not substituted native engine components.', '',
              '## Baseline versus final', '',
              '[baseline-comparison.csv](baseline-comparison.csv) includes only baseline-enumerated cells, with exact shape/size, '
              'scheduling/mode/recipe, three repetitions, known frozen revisions and the same Optane filesystem UUID. '
              'The baseline is the 360-trial diagnostic collector run (lock-based, original native logging, four addressing/visibility builds); '
              'it does not qualify the expanded component matrix. Baseline compiler identity was not recorded with these trials; '
              'a matched recipe does not establish compiler-controlled causality. Verified raw baseline rows are in '
              '[baseline.csv](baseline.csv). Baseline placement is recorded as a command request, '
              'whereas final placement is observed in each process. Baseline compiled components were not emitted by its old driver; '
              'their scope comes from its frozen build recipe, not invented result fields.', '',
              f"Matched complete baseline/final cells: {sum(r['status'] == 'matched' for r in comparisons)} / {len(comparisons)}. "
              'Unmatched cells retain an explicit reason. No cross-media, CC-policy, moving-profile or revision substitution is performed.', '',
              '## Persistence and proof limits', '',
              'File-backed workloads on an XFS DAX Optane filesystem are not the native RequireDaxPmem backend. '
              'The latter’s X86Clwb/CLWB/SFENCE execution, stress and recovery evidence is linked by the separate PMem qualification gate. '
              'Its passed prerequisite does not promote the campaign’s separate PMem cases or native-GC/native-PMem integration gaps '
              'to completed measurements. Reopen/process-exit fault tests do not establish physical power-loss durability.', '',
              '## Provenance and reproducibility', '']
    for label, path in inputs.items():
        lines.append('- ' + label + ': ' + link(path, output) + ' (`' + sha(Path(path).read_bytes()) + '`)')
    lines += ['', '- Runtime revision: `' + frozen['wasmtime']['revision'] + '`; frozen tree: `' + frozen['wasmtime']['tree_sha256'] + '`.',
              '- Compiler: `' + build['compiler']['sha256'] + '`; version: ' + md(build.get('rustc', 'not recorded')) + '.',
              '- Hardware/OS/NUMA and mounted backing: host/identity inputs above; suite placement is verified per raw process.',
              '- Binary binding and rehash verification are recorded on every selected CSV row. Missing or changed executables reject the attempt.',
              '- Generator hash: `' + sha(Path(__file__).read_bytes()) + '`; invocation and input digests are in [report-inputs.json](report-inputs.json).', '']
    if campaign.get('unavailable_counters'):
        lines += ['## Unavailable counters', '', *['- ' + md(item) for item in campaign['unavailable_counters']], '']
    if problems:
        lines += ['## Remaining gaps and rejected evidence', '', *['- ' + md(p) for p in problems], '']
    return '\n'.join(lines) + '\n'


def generate(campaign_dir, build_path, freeze_path, output, evidence, baseline=None, baseline_inputs=None):
    campaign_dir, build_path, freeze_path, output = map(lambda p: Path(p).resolve(), (campaign_dir, build_path, freeze_path, output))
    require(not output.exists(), 'refuse to overwrite report output: ' + str(output))
    campaign, identity, build, frozen, host = load_campaign(campaign_dir, build_path, freeze_path, evidence)
    coverage, attempts, selected, problems = gather(campaign_dir, campaign, build, evidence)
    provenance = dict(source_revision=frozen['wasmtime']['revision'], source_tree_sha256=frozen['wasmtime']['tree_sha256'],
                      source_freeze_sha256=identity['source_freeze_sha256'], compiler_sha256=build['compiler']['sha256'])
    data = tables(campaign, selected, provenance)
    moving = moving_rows(campaign, build, coverage, data['gc'])
    require(len(moving) == 14, 'campaign must explicitly enumerate fourteen moving profiles')
    comparisons, baseline_exclusions, old = [], [], []
    inputs = dict(campaign=campaign_dir / 'planned-cases.json', identity=campaign_dir / 'identity.json',
                  hardware=campaign_dir / 'host.json', build=build_path, source_freeze=freeze_path)
    if (campaign_dir / 'coverage.json').exists(): inputs['runner_coverage_snapshot'] = campaign_dir / 'coverage.json'
    if baseline is not None:
        require(baseline_inputs is not None, '--baseline requires --baseline-inputs')
        old, baseline_exclusions = baseline_rows(Path(baseline), Path(baseline_inputs), evidence)
        comparisons = baseline_comparisons(old, data['gc'], identity)
        inputs['baseline_build_inputs'] = Path(baseline_inputs).resolve()
        for phase in BASELINE_PHASES:
            for name in ('metadata', 'planned-cases', 'results'):
                path = Path(baseline).resolve() / phase / (name + '.json')
                if path.exists(): inputs['baseline_' + phase + '_' + name] = path
    else:
        problems.append('No baseline directory supplied; no baseline speedup or regression is computed.')
    if len(data['gc']) != 5880:
        problems.append(f"Expanded native GC timing coverage is incomplete: {len(data['gc'])}/5880 eligible measured trials.")
    problems += [f"Baseline excluded {item.get('phase')}/{item.get('index', '')}: {item['error']}" for item in baseline_exclusions]
    for case in coverage:
        if case['latest_status'] not in ('passed', 'unsupported') or case['rejected_attempts']:
            problems.append(f"{case['case_id']}: latest={case['latest_status']}; selected={case['selected_attempt'] or 'none'}; {case.get('latest_error', case['reasons'])}")
    output.mkdir(parents=True)
    for name, rows in data.items():
        write_csv(output / (name.replace('_', '-') + '.csv'), rows)
    for name, rows in [('coverage', coverage), ('attempts', attempts), ('moving-profiles', moving),
                       ('baseline', old), ('baseline-comparison', comparisons), ('baseline-exclusions', baseline_exclusions)]:
        write_csv(output / (name + '.csv'), rows)
    metadata = dict(schema_version=1, input_hashes={k: sha(Path(v).read_bytes()) for k, v in inputs.items()},
                    inputs={k: str(v) for k, v in inputs.items()},
                    generator_sha256=sha(Path(__file__).read_bytes()), invocation=sys.argv,
                    path_mappings=[(a, str(b)) for a, b in evidence.mappings], binary_rehash_required=True,
                    selected_attempts={k: str(v[2]) for k, v in selected.items()},
                    verification_scope='raw hashes + frozen contracts + placement + build binding + binary mode',
                    unavailable_counters=campaign.get('unavailable_counters', []))
    (output / 'report-inputs.json').write_text(json.dumps(metadata, indent=2, sort_keys=True) + '\n')
    (output / 'REPORT.md').write_text(render_report(output, campaign, identity, build, frozen, data, coverage, attempts,
                                                  problems, moving, comparisons, inputs))
    return dict(tables=data, coverage=coverage, attempts=attempts, moving=moving, comparisons=comparisons, problems=problems)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--campaign', type=Path, required=True)
    parser.add_argument('--build', type=Path, required=True)
    parser.add_argument('--freeze', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--baseline-inputs', type=Path)
    parser.add_argument('--path-map', action='append', default=[], metavar='REMOTE=LOCAL')
    args = parser.parse_args(argv)
    try:
        mappings = []
        for value in args.path_map:
            require('=' in value, 'path map must be REMOTE=LOCAL')
            source, destination = value.split('=', 1)
            require(Path(source).is_absolute() and Path(destination).is_absolute(), 'path map prefixes must be absolute')
            mappings.append((source, destination))
        result = generate(args.campaign, args.build, args.freeze, args.output,
                          Evidence(mappings), args.baseline, args.baseline_inputs)
        print(f"Report written to {args.output}; {len(result['tables']['gc'])}/5880 verified measured GC trials; "
              f"{sum(a.get('evidence_rejected', False) for a in result['attempts'])} evidence rejections.")
        return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, 'all-component report: ' + str(error) + '\n')


if __name__ == '__main__':
    raise SystemExit(main())
