#!/usr/bin/env python3
"""Qualify table read witnesses under every nondefault concurrency policy."""
import argparse
import gzip
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import time
import tomllib

ROOT = Path(__file__).resolve().parents[3]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--target-dir', type=Path, required=True)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    spec = importlib.util.spec_from_file_location('table_comparison', Path(__file__).with_name('run.py'))
    shared = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(shared)
    before = shared.qualified_inventory(ROOT)
    defaults = tomllib.loads((ROOT / 'crates/wasmtime/Cargo.toml').read_text())['features']['default']
    defaults = [name for name in defaults if not name.startswith('transaction-cc-')]
    policies = ['nowait-abort', 'optimistic-validation', 'strict-2pl',
                'timestamp-ordering', 'wait-die', 'wound-wait']
    cases = [(policy, False, 'atomic_read_witness') for policy in policies]
    cases.append(('optimistic-validation', True, 'borrowed'))
    report = dict(source_commit=shared.git(ROOT, 'rev-parse', 'HEAD'),
                  source_sha256=before, runner_sha256=shared.sha(Path(__file__)),
                  cases=[], passed=False)
    for policy, mvcc, selector in cases:
        name = policy + ('-mvcc-borrowed' if mvcc else '-single-witness')
        features = defaults + ['transaction-gc-reference', 'transaction-gc-parallel',
                               'transaction-cc-' + policy]
        if mvcc:
            features.append('transaction-mvcc')
        command = ['cargo', 'test', '--offline', '--locked', '--no-default-features',
                   '-j4', '--target-dir', str(args.target_dir.resolve()),
                   '-p', 'wasmtime', '--lib', '--features', ','.join(features),
                   selector, '--', '--test-threads=4']
        print('START ' + name, flush=True)
        log = output / (name + '.log')
        start = time.monotonic()
        with log.open('xb') as stream:
            result = subprocess.run(command, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT)
        data = log.read_bytes()
        text = data.decode(errors='replace')
        summaries = re.findall(r'test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;', text)
        stable = shared.qualified_inventory(ROOT) == before
        passed = result.returncode == 0 and stable and len(summaries) == 1
        passed = passed and summaries[0][0] == 'ok' and int(summaries[0][1]) > 0 and int(summaries[0][2]) == 0
        compressed = log.with_suffix('.log.gz')
        compressed.write_bytes(gzip.compress(data, mtime=0))
        receipt = dict(case=name, command=command, seconds=time.monotonic() - start,
                       exit_code=result.returncode, source_stable=stable, passed=passed,
                       summaries=summaries, log_sha256=hashlib.sha256(data).hexdigest(),
                       archived_log=compressed.name, gzip_sha256=shared.sha(compressed))
        report['cases'].append(receipt)
        shared.save(output / 'results.json', report)
        print(json.dumps(receipt), flush=True)
        if not passed:
            print(text[-12000:], flush=True)
            return 1
    report['passed'] = True
    shared.save(output / 'results.json', report)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
