#!/usr/bin/env python3
"""Pair immutable native benchmark outputs; preserve every measured observation."""
import argparse
import csv
import hashlib
import importlib.util
import json
from pathlib import Path
import statistics


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def require(ok, message):
    if not ok:
        raise ValueError(message)


def numeric(value, prefix=''):
    result = {}
    if isinstance(value, dict):
        for key, item in value.items():
            result.update(numeric(item, prefix + '.' + key if prefix else key))
    elif isinstance(value, (int, float)) and not isinstance(value, bool):
        result[prefix] = value
    elif isinstance(value, list) and value and all(isinstance(n, (int, float)) for n in value):
        for label, number in [('mean', statistics.mean(value)), ('median', statistics.median(value)),
                              ('min', min(value)), ('max', max(value)), ('first', value[0]), ('last', value[-1])]:
            result[prefix + '.' + label] = number
    return result


def write_csv(path, rows):
    if not rows:
        return
    with path.open('w') as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]), lineterminator='\n')
        writer.writeheader()
        writer.writerows(rows)


def analyze(campaign, output):
    require(not output.exists(), 'use a fresh report directory')
    completion = json.loads((campaign / 'completion.json').read_text())
    plan = json.loads((campaign / 'plan.json').read_text())
    host = json.loads((campaign / 'host.json').read_text())
    build_path = Path(host['build_path'])
    require(sha(build_path) == host['build_sha256'] == completion['build_sha256'], 'build manifest changed')
    build = json.loads(build_path.read_text())
    artifacts = {(a['label'], a['visibility']): a for a in build['artifacts']}
    for artifact in artifacts.values():
        require(sha(Path(artifact['binary'])) == artifact['binary_sha256'], 'binary changed')
    validator = Path(__file__).with_name('compare.py')
    require(sha(validator) == host['runner_sha256'], 'native validator differs from campaign runner')
    spec = importlib.util.spec_from_file_location('offset_compare_validator', validator)
    contracts = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(contracts)
    require(completion['status'] == 'all-native-processes-passed', 'campaign is incomplete')
    require(completion['plan_sha256'] == sha(campaign / 'plan.json'), 'plan hash changed')
    require(len(plan['cases']) == completion['cases'], 'case count changed')
    grouped, sources, wasm_identities = {}, {}, set()
    for case in plan['cases']:
        folder = campaign / 'cases' / case['id']
        receipt = json.loads((folder / 'receipt.json').read_text())
        require(receipt['case'] == case and receipt['exit_code'] == 0, 'case failed or changed')
        raw = folder / 'stdout.json'
        require(sha(raw) == receipt['stdout_sha256'], 'stdout hash changed')
        require(sha(folder / 'stderr.log') == receipt['stderr_sha256'], 'stderr hash changed')
        sources[case['id']] = dict(receipt_sha256=sha(folder / 'receipt.json'), stdout_sha256=sha(raw))
        value = json.loads(raw.read_text())
        components = value['build']['compiled_components']
        require('concurrency_control: LockBased' in components and 'addressing: PersistentOffset' in components,
                'wrong runtime components')
        visibility = 'Mvcc' if case['visibility'] == 'mvcc' else 'SingleVersion'
        require('visibility: ' + visibility in components, 'wrong runtime visibility')
        wasm_identities.add((value['fixture']['wat_fnv1a64'], value['fixture']['wat_bytes']))
        contracts.validate_native(value, case, campaign / 'stores' / case['id'],
                                  plan['reads'], plan['repeat_reads'], plan['log_blocks'])
        expected_artifact = artifacts[(case['label'], case['visibility'])]
        require(receipt['binary_sha256'] == expected_artifact['binary_sha256'], 'wrong case binary binding')
        metrics = numeric(value)
        key = (case['visibility'], case['parents'], case['updates'])
        trial = grouped.setdefault(key, {}).setdefault(case['repetition'], {})
        require(case['label'] not in trial, 'duplicate trial')
        trial[case['label']] = metrics
    require(len(wasm_identities) == 1, 'guest program differs between cases')
    rows, pairs = [], []
    for key, trials in sorted(grouped.items()):
        require(len(trials) == plan['repetitions'], 'missing repetitions')
        require(all(set(pair) == {'old', 'new'} for pair in trials.values()), 'unpaired trial')
        names = set.intersection(*(set(metrics) for pair in trials.values() for metrics in pair.values()))
        for name in sorted(names):
            old = [trials[n]['old'][name] for n in sorted(trials)]
            new = [trials[n]['new'][name] for n in sorted(trials)]
            ratios = [a / b for a, b in zip(old, new) if a > 0 and b > 0]
            rows.append(dict(visibility=key[0], parents=key[1], updates=key[2], metric=name,
                repetitions=len(trials), old_median=statistics.median(old), new_median=statistics.median(new),
                old_min=min(old), old_max=max(old), new_min=min(new), new_max=max(new),
                old_over_new_paired_median=statistics.median(ratios) if len(ratios) == len(trials) else '',
                ratio_min=min(ratios) if ratios else '', ratio_max=max(ratios) if ratios else ''))
            for repetition, a, b in zip(sorted(trials), old, new):
                pairs.append(dict(visibility=key[0], parents=key[1], updates=key[2],
                    repetition=repetition, metric=name, old=a, new=b,
                    old_over_new=a / b if a > 0 and b > 0 else ''))
    output.mkdir(parents=True)
    write_csv(output / 'summary.csv', rows)
    write_csv(output / 'pairs.csv', pairs)
    (output / 'summary.json').write_text(json.dumps(rows, indent=2) + '\n')
    (output / 'inputs.json').write_text(json.dumps(dict(campaign=str(campaign),
         completion_sha256=sha(campaign / 'completion.json'), plan_sha256=sha(campaign / 'plan.json'),
         analyzer_sha256=sha(Path(__file__)), case_hashes=sources), indent=2) + '\n')
    print(f'{len(plan["cases"])} native observations verified; {len(rows)} metric groups')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--campaign', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    analyze(args.campaign.resolve(), args.output.resolve())
