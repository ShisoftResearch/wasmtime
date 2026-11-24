#!/usr/bin/env python3
"""Run exhaustive TLC checks. Safe cases must pass; each control must violate the
named temporal property (exit 13) or invariant (exit 12)."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR', str(Path.home() / '.local/lib/tla2tools.jar')))
SPEC = 'WaitDieSharedLockLiveness.tla'
# case -> None (must pass) | ('temporal', name) | ('invariant', name)
CASES = {'wd_queued': None,
         'wd_queued_five': None,
         'wd_unqueued': ('temporal', 'Termination'),
         'wd_unqueued_two': ('temporal', 'Termination'),
         'ww_unqueued': ('temporal', 'Termination'),
         'ww_queued': None,
         'ww_queued_five': None,
         'wd_queued_die_witness': ('invariant', 'NoDieOnQueue'),
         'ww_queued_wait_witness': ('invariant', 'NoWaitOnQueue')}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, expect in CASES.items():
        with tempfile.TemporaryDirectory(prefix='wd-liveness-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx2g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', '4', '-metadir', tmp, '-config', case + '.cfg', SPEC]
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=900)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', run.stdout)
        if expect is None:
            ok = run.returncode == 0 and 'No error has been found' in run.stdout
        elif expect[0] == 'temporal':
            ok = run.returncode == 13 and 'Temporal properties were violated' in run.stdout
        else:
            ok = run.returncode == 12 and f'Invariant {expect[1]} is violated' in run.stdout
        results.append({'case': case, 'expected': expect, 'exit_code': run.returncode, 'passed': ok,
                        'counts': dict(zip(['generated', 'distinct', 'queued'],
                                           [int(v.replace(',', '')) for v in counts.groups()])) if counts else None})
        print(json.dumps(results[-1]), flush=True)
        if not ok:
            print(run.stdout[-5000:], flush=True)
    sources = [HERE / SPEC, HERE / 'check.py', HERE / 'README.md', *sorted(HERE.glob('*.cfg'))]
    report = {'java': subprocess.run(['java', '-version'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
              text=True).stdout, 'jar': str(JAR), 'jar_sha256': sha(JAR),
              'source_sha256': {p.name: sha(p) for p in sources}, 'results': results}
    (evidence / 'checks.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
