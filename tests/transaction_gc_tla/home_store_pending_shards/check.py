#!/usr/bin/env python3
"""Run exhaustive TLC checks; each control must fail the way it names."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR', Path.home() / '.local/lib/tla2tools.jar'))
# case -> expected outcome: None (no error; the cfgs turn deadlock checking
# off, terminal states are the end of the bounded run) or an invariant name
# (exit 12).
CASES = {'safe': None,
         'redundant_mark_after_unlock': None,
         'bad_mark_before_lock': 'QuiescentDrained',
         'bad_clear_after_unlock': 'QuiescentDrained',
         'bad_clear_after_install': 'QuiescentDrained',
         'bad_release_clear_on_candidates': 'QuiescentDrained',
         'bad_no_release_mark': 'QuiescentDrained',
         'bad_skip_without_request': 'QuiescentDrained',
         'witness_skip': 'NoSkippedShard'}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, expect in CASES.items():
        with tempfile.TemporaryDirectory(prefix='home-store-pending-shards-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx4g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', '8', '-metadir', tmp, '-config', case + '.cfg',
                   'HomeStorePendingShards.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=7200)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, '
                           r'([\d,]+) states left on queue', run.stdout)
        if expect is None:
            passed = run.returncode == 0 and 'No error has been found' in run.stdout
        elif expect == 'deadlock':
            passed = run.returncode == 11 and 'Deadlock reached' in run.stdout
        else:
            violated = re.findall(r'Invariant (\w+) is violated', run.stdout)
            passed = run.returncode == 12 and violated[:1] == [expect]
        results.append({'case': case, 'expected': expect or 'pass', 'exit_code': run.returncode,
                        'passed': passed,
                        'counts': dict(zip(['generated', 'distinct', 'queued'],
                                           [int(v.replace(',', '')) for v in counts.groups()]))
                        if counts else None})
        print(json.dumps(results[-1]), flush=True)
        if not passed:
            print(run.stdout[-5000:], flush=True)
    sources = [HERE / 'HomeStorePendingShards.tla', HERE / 'check.py', HERE / 'README.md',
               *sorted(HERE.glob('*.cfg'))]
    report = {'java': subprocess.run(['java', '-version'], stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, text=True).stdout,
              'jar': str(JAR), 'jar_sha256': sha(JAR),
              'source_sha256': {p.name: sha(p) for p in sources if p.exists()},
              'results': results}
    (evidence / 'checks.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if all(r['passed'] for r in results) else 1


if __name__ == '__main__':
    raise SystemExit(main())
