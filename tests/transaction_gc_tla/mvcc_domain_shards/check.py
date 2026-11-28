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
# case -> expected outcome: None (no error, deadlock checking on), an
# invariant name (exit 12), or 'deadlock' (exit 11).
CASES = {'safe': None,
         'bad_lazy_order': 'deadlock',
         'bad_missing_shard': 'SnapshotReads',
         'bad_prune_ignores_snapshots': 'SnapshotReads',
         'witness_parallel_prepare': 'NoParallelPrepare',
         'witness_spanning_prepare': 'NoSpanningPrepare'}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, expect in CASES.items():
        with tempfile.TemporaryDirectory(prefix='mvcc-domain-shards-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx4g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', '8', '-metadir', tmp, '-config', case + '.cfg',
                   'MvccDomainShards.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=1800)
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
    sources = [HERE / 'MvccDomainShards.tla', HERE / 'check.py', HERE / 'README.md',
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
