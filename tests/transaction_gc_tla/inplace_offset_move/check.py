#!/usr/bin/env python3
"""Run exhaustive TLC checks; negative controls must violate their named invariant.

Usage: ./check.py [case ...]   (no argument: every case)
"""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR', str(Path.home() / '.local/lib/tla2tools.jar')))
SPEC = 'InPlaceOffsetMove'
WORKERS = os.environ.get('TLC_WORKERS', 'auto')
HEAP = os.environ.get('TLC_HEAP', '12g')
# case -> invariant TLC must report violated (None: the case must pass)
CASES = {
    'safe_undo': None,
    'safe_redo': None,
    'redundant_keep_bodies_undo': None,
    'redundant_keep_bodies_redo': None,
    'redundant_strict_bodies_no_cut_undo': None,
    'redundant_strict_bodies_no_cut_redo': None,
    'bad_no_cut_undo': 'CurrentReadCorrect',
    'bad_no_cut_redo': 'CurrentReadCorrect',
    'bad_keep_bodies_no_cut_undo': 'CurrentReadCorrect',
    'bad_keep_bodies_no_cut_redo': 'CurrentReadCorrect',
    'bad_move_undrained_redo': 'CurrentReadCorrect',
    'witness_leftover_at_move_undo': 'NoLeftoverAtMove',
    'witness_leftover_at_move_redo': 'NoLeftoverAtMove',
    'witness_crash_copied_undo': 'NoCrashCopied',
    'witness_crash_copied_redo': 'NoCrashCopied',
    'witness_crash_sealed_undo': 'NoCrashSealed',
    'witness_crash_sealed_redo': 'NoCrashSealed',
    'witness_replay_after_move_undo': 'NoReplayAfterMove',
    'witness_replay_after_move_redo': 'NoReplayAfterMove',
    'witness_deferred_move_redo': 'NoDeferredMove',
}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main(selected):
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, invariant in CASES.items():
        if selected and case not in selected:
            continue
        with tempfile.TemporaryDirectory(prefix='inplace-offset-move-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', f'-Xmx{HEAP}', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', WORKERS, '-metadir', tmp, '-config', case + '.cfg',
                   SPEC + '.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=3600)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, '
                           r'([\d,]+) states left on queue', run.stdout)
        depth = re.search(r'depth of the complete state graph search is (\d+)', run.stdout)
        trace = len(re.findall(r'^State \d+:', run.stdout, re.M))
        if invariant is None:
            passed = run.returncode == 0 and 'No error has been found' in run.stdout
        else:
            passed = run.returncode == 12 and f'Invariant {invariant} is violated' in run.stdout
        results.append({
            'case': case, 'expected_invariant': invariant, 'exit_code': run.returncode,
            'passed': passed,
            'counts': dict(zip(['generated', 'distinct', 'queued'],
                               [int(v.replace(',', '')) for v in counts.groups()]))
            if counts else None,
            'depth': int(depth.group(1)) if depth else None,
            'trace_states': trace or None,
        })
        print(json.dumps(results[-1]), flush=True)
        if not passed:
            print(run.stdout[-5000:], flush=True)
    sources = [HERE / (SPEC + '.tla'), HERE / 'check.py', HERE / 'README.md',
               *sorted(HERE.glob('*.cfg'))]
    report = {
        'java': subprocess.run(['java', '-version'], stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True).stdout,
        'jar': str(JAR), 'jar_sha256': sha(JAR),
        'source_sha256': {p.name: sha(p) for p in sources if p.exists()},
        'results': results,
    }
    if not selected:
        (evidence / 'checks.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if all(r['passed'] for r in results) else 1


if __name__ == '__main__':
    raise SystemExit(main(set(sys.argv[1:])))
