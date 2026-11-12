#!/usr/bin/env python3
"""Run exhaustive TLC checks; negative controls must violate their named invariant."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR', '/home/shisoft/.cache/wasmtime-gc-tlc/offset-abi-2026-11-10/tla2tools.jar'))
CASES = {'safe': None, 'safe_edge_limit': None, 'safe_underfilled': None, 'safe_capacity_one': None, 'finish_before_flush': 'NoFinishedHidden',
         'drop_buffer': 'ReadObligationsOwned', 'ignore_active': 'NoFalseCompletion',
         'witness_parallel': 'NoParallelWitness', 'witness_partial_import': 'NoPartialImportWitness',
         'witness_finish': 'NoFinishWitness', 'witness_full_flush': 'NoFullFlushWitness',
         'witness_duplicate': 'NoDuplicateWitness',
         'witness_cancel_join': 'NoCancelJoinWitness', 'witness_error_join': 'NoErrorJoinWitness'}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, invariant in CASES.items():
        with tempfile.TemporaryDirectory(prefix='parallel-mark-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx2g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', '1', '-metadir', tmp, '-config', case + '.cfg',
                   'ParallelMarkBatching.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=180)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', run.stdout)
        expected = (run.returncode == 0 and 'No error has been found' in run.stdout) if invariant is None else (
            run.returncode == 12 and f'Invariant {invariant} is violated' in run.stdout)
        results.append({'case': case, 'expected_invariant': invariant, 'exit_code': run.returncode,
                        'passed': expected, 'counts': dict(zip(['generated','distinct','queued'],
                         [int(v.replace(',', '')) for v in counts.groups()])) if counts else None})
        print(json.dumps(results[-1]), flush=True)
        if not expected:
            print(run.stdout[-5000:], flush=True)
    sources = [HERE/'ParallelMarkBatching.tla', HERE/'check.py', HERE/'README.md', *sorted(HERE.glob('*.cfg'))]
    report = {'java': subprocess.run(['java','-version'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
              text=True).stdout, 'jar': str(JAR), 'jar_sha256': sha(JAR),
              'source_sha256': {p.name: sha(p) for p in sources}, 'results': results}
    (evidence/'checks.json').write_text(json.dumps(report, indent=2)+'\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
