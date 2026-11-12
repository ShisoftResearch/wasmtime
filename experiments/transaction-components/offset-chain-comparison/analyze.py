#!/usr/bin/env python3
"""Verify baseline/optimized/table trials, including zero-history read controls."""
import argparse
import csv
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import statistics

VARIANTS = ('baseline-offset', 'optimized-offset', 'object-table')
COMPARISONS = (('optimized-offset', 'baseline-offset'),
               ('optimized-offset', 'object-table'),
               ('baseline-offset', 'object-table'))


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def require(ok, message):
    if not ok:
        raise ValueError(message)


def is_number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def numeric(value, prefix=''):
    result = {}
    if isinstance(value, dict):
        for key, item in value.items():
            result.update(numeric(item, prefix + '.' + key if prefix else key))
    elif is_number(value):
        require(math.isfinite(value), 'nonfinite metric: ' + prefix)
        result[prefix] = value
    elif isinstance(value, list) and value and all(is_number(n) for n in value):
        require(all(math.isfinite(n) for n in value), 'nonfinite samples: ' + prefix)
        for label, number in [('mean', statistics.mean(value)), ('median', statistics.median(value)),
                              ('min', min(value)), ('max', max(value)),
                              ('first', value[0]), ('last', value[-1])]:
            result[prefix + '.' + label] = number
    return result


def write_csv(path, rows):
    if not rows:
        return
    with path.open('w', newline='') as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]), lineterminator='\n')
        writer.writeheader()
        writer.writerows(rows)


def verify_samples(group, count, context):
    samples = group['latency_ns']
    require(group['count'] == len(samples) == count, context + ': sample count')
    require(all(type(n) is int and n >= 0 for n in samples), context + ': invalid duration')
    require(group['total_ns'] == sum(samples), context + ': duration sum')
    require(group['wall_loop_ns'] >= group['total_ns'], context + ': invalid loop wall time')


def verify_read_contract(raw, case, plan):
    expected = 7 + case['updates']
    repeats = plan['repeat_reads']
    checksum = repeats * expected + repeats * (repeats - 1) // 2
    for stage in ('reads', 'reopened_reads'):
        reads = raw[stage]
        require(reads['first_alias']['checksum'] == expected, stage + ': first alias checksum')
        for path in ('alias', 'child'):
            verify_samples(reads[path + '_per_transaction'], plan['reads'], stage + '/' + path)
        repeat = reads['repeat_in_one_transaction']
        require(repeat['iterations_per_transaction'] == repeats
                and repeat['expected_checksum'] == checksum, stage + ': repeat geometry')
        for path in ('alias', 'child', 'child_precast'):
            if repeats:
                require(repeat[path]['checksum'] == checksum, stage + ': repeat checksum')
            else:
                require(repeat[path] is None, stage + ': unexpected repeat call')
        require(reads['zero_history_repeat_child'] == (repeat['child'] if case['updates'] == 0 else None),
                stage + ': zero-history metric must bind the actual direct-child repeat call')
        status = reads['automatic_gc']
        require(status['enabled'] is False and status['maintenance_calls'] == 0
                and status['completed_cycles'] == 0 and status['last_error'] is None,
                stage + ': automatic GC contaminated timing')
    require(raw['reads']['old_host_alias']['checksum'] == expected, 'old host alias value')
    require(raw['gc']['marked_objects'] == case['parents'] + 2, 'GC marked-object oracle')


def analyze(campaign, output):
    require(not output.exists(), 'use a fresh report directory')
    completion = json.loads((campaign / 'completion.json').read_text())
    plan = json.loads((campaign / 'plan.json').read_text())
    host = json.loads((campaign / 'host.json').read_text())
    build_path = Path(host['build_path'])
    require(sha(build_path) == host['build_sha256'] == completion['build_sha256'],
            'build manifest changed')
    build = json.loads(build_path.read_text())
    artifacts = {(a['label'], a['visibility']): a for a in build['artifacts']}
    require(len(artifacts) == len(build['artifacts']), 'duplicate build artifact')
    require(set(artifacts) == {(v, p) for v in VARIANTS for p in ('single', 'mvcc')},
            'three variants with both visibility profiles required')
    for (variant, _), artifact in artifacts.items():
        require(artifact['addressing'] == ('table' if variant == 'object-table' else 'offset'),
                'artifact addressing differs from variant')
        require(sha(Path(artifact['binary'])) == artifact['binary_sha256'], 'binary changed')
    validator = Path(__file__).with_name('compare.py')
    require(sha(validator) == host['runner_sha256'] == sha(campaign / 'runner.py'),
            'native validator differs from campaign runner')
    spec = importlib.util.spec_from_file_location('offset_compare_validator', validator)
    contracts = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(contracts)
    require(tuple(contracts.VARIANTS) == VARIANTS, 'controller variant contract differs')
    require(completion['status'] == 'all-native-processes-passed', 'campaign is incomplete')
    require(completion['plan_sha256'] == sha(campaign / 'plan.json'), 'plan hash changed')
    require(len(plan['cases']) == completion['cases'] and plan['cases'], 'case count changed/empty')
    require(type(plan['repetitions']) is int and plan['repetitions'] > 0, 'invalid repetitions')
    grouped, sources, wasm_identities, seen, observations = {}, {}, set(), set(), []
    for case in plan['cases']:
        case_id = case['id']
        require(case_id not in seen and Path(case_id).name == case_id, 'duplicate/invalid case ID')
        seen.add(case_id)
        require(case['label'] in VARIANTS and case['visibility'] in ('single', 'mvcc'), 'unknown profile')
        require(type(case['repetition']) is int and 1 <= case['repetition'] <= plan['repetitions'],
                'invalid repetition')
        folder = campaign / 'cases' / case_id
        receipt = json.loads((folder / 'receipt.json').read_text())
        require(receipt['case'] == case and receipt['exit_code'] == 0, 'case failed or changed')
        raw = folder / 'stdout.json'
        require(sha(raw) == receipt['stdout_sha256'], 'stdout hash changed')
        require(sha(folder / 'stderr.log') == receipt['stderr_sha256'], 'stderr hash changed')
        validated = json.loads((folder / 'validated.json').read_text())
        require(validated['case'] == case and validated['status'] == 'native-contract-passed'
                and validated['stdout_sha256'] == receipt['stdout_sha256']
                and validated['validator_sha256'] == host['runner_sha256'], 'validation receipt changed')
        sources[case_id] = dict(receipt_sha256=sha(folder / 'receipt.json'), stdout_sha256=sha(raw),
                               stderr_sha256=sha(folder / 'stderr.log'),
                               validated_sha256=sha(folder / 'validated.json'))
        value = json.loads(raw.read_text())
        contracts.validate_native(value, case, campaign / 'stores' / case_id,
                                  plan['reads'], plan['repeat_reads'], plan['log_blocks'])
        mode = 'ObjectTable' if case['label'] == 'object-table' else 'PersistentOffset'
        require(value['build']['addressing_mode'] == mode, 'wrong actual addressing mode')
        verify_samples(value['writes']['native_calls'], case['updates'], 'writes')
        verify_read_contract(value, case, plan)
        wasm_identities.add((value['fixture']['wat_fnv1a64'], value['fixture']['wat_bytes']))
        artifact = artifacts[(case['label'], case['visibility'])]
        require(receipt['binary_sha256'] == artifact['binary_sha256'], 'wrong case binary binding')
        metrics = numeric(value)
        key = (case['visibility'], case['parents'], case['updates'])
        trial = grouped.setdefault(key, {}).setdefault(case['repetition'], {})
        require(case['label'] not in trial, 'duplicate trial variant')
        trial[case['label']] = metrics
        for name, number in sorted(metrics.items()):
            observations.append(dict(case_id=case_id, visibility=key[0], parents=key[1], updates=key[2],
                repetition=case['repetition'], variant=case['label'], metric=name, value=number))
    require(len(wasm_identities) == 1, 'guest program differs between cases')
    rows, pairs, comparison_rows = [], [], []
    for key, trials in sorted(grouped.items()):
        require(set(trials) == set(range(1, plan['repetitions'] + 1)), 'missing repetitions')
        require(all(set(trial) == set(VARIANTS) for trial in trials.values()), 'unmatched three-way trial')
        names = set.union(*(set(metrics) for trial in trials.values() for metrics in trial.values()))
        common = dict(visibility=key[0], parents=key[1], updates=key[2])
        for name in sorted(names):
            for variant in VARIANTS:
                values = [trials[n][variant][name] for n in sorted(trials) if name in trials[n][variant]]
                rows.append(dict(**common, variant=variant, metric=name,
                    repetitions=plan['repetitions'], observations=len(values),
                    median=statistics.median(values) if values else None,
                    min=min(values) if values else None, max=max(values) if values else None))
            for numerator, denominator in COMPARISONS:
                ratios = []
                for repetition in sorted(trials):
                    a = trials[repetition][numerator].get(name)
                    b = trials[repetition][denominator].get(name)
                    ratio = a / b if a is not None and b is not None and a > 0 and b > 0 else None
                    if ratio is not None:
                        ratios.append(ratio)
                    pairs.append(dict(**common, repetition=repetition, metric=name,
                        numerator=numerator, denominator=denominator,
                        numerator_value=a, denominator_value=b, numerator_over_denominator=ratio))
                complete = len(ratios) == plan['repetitions']
                comparison_rows.append(dict(**common, metric=name, numerator=numerator,
                    denominator=denominator, repetitions=plan['repetitions'],
                    positive_pairs=len(ratios), complete=complete,
                    paired_ratio_median=statistics.median(ratios) if complete else None,
                    ratio_min=min(ratios) if complete else None, ratio_max=max(ratios) if complete else None))
    output.mkdir(parents=True)
    for name, data in [('summary', rows), ('pairwise_summary', comparison_rows)]:
        write_csv(output / (name + '.csv'), data)
        (output / (name + '.json')).write_text(json.dumps(data, indent=2, allow_nan=False) + '\n')
    write_csv(output / 'pairs.csv', pairs)
    write_csv(output / 'observations.csv', observations)
    bindings = dict(schema='offset-chain-three-way-analysis-v1', campaign=str(campaign),
        variants=VARIANTS, comparisons=COMPARISONS,
        completion_sha256=sha(campaign / 'completion.json'), plan_sha256=sha(campaign / 'plan.json'),
        host_sha256=sha(campaign / 'host.json'), build_path=str(build_path), build_sha256=sha(build_path),
        runner_sha256=sha(validator), analyzer_sha256=sha(Path(__file__)), case_hashes=sources,
        runtime_sources=build['sources'], common_driver_sha256=build['common_driver_sha256'],
        binary_sha256={v + '/' + p: a['binary_sha256'] for (v, p), a in artifacts.items()},
        generated_sha256={p.name: sha(p) for p in sorted(output.iterdir()) if p.is_file()})
    (output / 'inputs.json').write_text(json.dumps(bindings, indent=2) + '\n')
    print(f'{len(plan["cases"])} native observations verified; {len(rows)} variant metric groups')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--campaign', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    analyze(args.campaign.resolve(), args.output.resolve())
