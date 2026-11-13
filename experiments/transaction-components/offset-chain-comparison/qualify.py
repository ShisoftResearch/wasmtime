#!/usr/bin/env python3
"""Run frozen native regression profiles and retain exact commands and logs."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import re
import subprocess
import time

ROOT = Path(__file__).resolve().parents[3]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inventory():
    names = subprocess.check_output(
        ['git', 'ls-files', '-co', '--exclude-standard', '--', 'crates', 'tests',
         'src', 'Cargo.toml', 'Cargo.lock', 'build.rs'], cwd=ROOT, text=True).splitlines()
    return {name: digest(ROOT / name) for name in sorted(set(names)) if (ROOT / name).is_file()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--target-dir', type=Path, required=True)
    parser.add_argument('--case', action='append')
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    before = inventory()
    cases = []
    for offset in [True, False]:
        for mvcc in [True, False]:
            features = ['transaction-gc-reference', 'transaction-gc-parallel']
            if offset:
                features += ['transaction-address-offset', 'transaction-gc-offset-moving']
            if mvcc:
                features += ['transaction-mvcc']
            cases.append(('library-' + ('offset' if offset else 'table') + '-' +
                          ('mvcc' if mvcc else 'single'), features,
                          ['-p', 'wasmtime', '--lib', '--', '--test-threads=4']))
    for moving in [False, True]:
        for mvcc in [False, True]:
            features = ['transaction-address-offset', 'transaction-gc-reference', 'transaction-gc-parallel']
            if moving:
                features += ['transaction-gc-offset-moving']
            if mvcc:
                features += ['transaction-mvcc']
            cases.append(('native-' + ('moving' if moving else 'nonmoving') + '-' +
                          ('mvcc' if mvcc else 'single'), features,
                          ['--test', 'transaction_offset_forward_chain',
                           '--test', 'transaction_offset_mutator', '--', '--nocapture', '--test-threads=1']))
    cases.append(('library-offset-mvcc-call-hook',
                  ['transaction-address-offset', 'transaction-gc-offset-moving',
                   'transaction-gc-reference', 'transaction-gc-parallel', 'transaction-mvcc', 'call-hook'],
                  ['-p', 'wasmtime', '--lib', 'mutator', '--', '--test-threads=4']))
    cases.append(('library-table-mvcc-call-hook',
                  ['transaction-gc-reference', 'transaction-gc-parallel',
                   'transaction-mvcc', 'call-hook'],
                  ['-p', 'wasmtime', '--lib', 'mutator', '--', '--test-threads=4']))
    for mvcc in [False, True]:
        features = ['transaction-gc-reference', 'transaction-gc-parallel']
        if mvcc:
            features += ['transaction-mvcc']
        cases.append(('native-table-' + ('mvcc' if mvcc else 'single'), features,
                      ['--test', 'transaction_meeting_contract',
                       '--test', 'transaction_reference_boundaries',
                       '--test', 'transaction_gc', '--test', 'transaction_reopen',
                       '--', '--test-threads=4']))
    if args.case:
        unknown = set(args.case) - {case[0] for case in cases}
        if unknown:
            raise ValueError(f'unknown cases: {unknown}')
        cases = [case for case in cases if case[0] in args.case]
    report = dict(source_commit=subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip(),
                  source_sha256=before, cases=[], passed=False)
    for name, features, tail in cases:
        command = ['cargo', 'test', '--offline', '--locked', '-j4', '--target-dir',
                   str(args.target_dir.resolve()), '--features', ','.join(features), *tail]
        print('START ' + name, flush=True)
        start = time.monotonic()
        log = args.output / (name + '.log')
        with log.open('wb') as stream:
            run = subprocess.run(command, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT)
        text = log.read_text(errors='replace')
        results = re.findall(r'test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;', text)
        test_targets = [tail[i + 1] for i, option in enumerate(tail) if option == '--test']
        expected_summaries = len(test_targets) or 1
        complete = len(results) >= expected_summaries
        exercised = ((not test_targets and not name.endswith('-call-hook'))
                     or all(int(p) > 0 for _, p, _, _ in results))
        stable = inventory() == before
        receipt = dict(case=name, command=command, exit_code=run.returncode,
                       seconds=time.monotonic()-start, source_stable=stable,
                       test_targets=test_targets, expected_summaries=expected_summaries,
                       summaries_complete=complete, native_tests_exercised=exercised,
                       results=[dict(status=s, passed=int(p), failed=int(f), ignored=int(i))
                                for s, p, f, i in results], log_sha256=digest(log))
        compressed = log.with_suffix('.log.gz')
        compressed.write_bytes(gzip.compress(log.read_bytes(), mtime=0))
        receipt.update(archived_log=compressed.name, gzip_sha256=digest(compressed))
        report['cases'].append(receipt)
        (args.output / 'qualification.json').write_text(json.dumps(report, indent=2) + '\n')
        print(json.dumps(receipt), flush=True)
        if (run.returncode or not stable or not complete or not exercised
                or any(s != 'ok' or int(f) for s, _, f, _ in results)):
            print(text[-16000:], flush=True)
            return 1
    report['passed'] = True
    (args.output / 'qualification.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
