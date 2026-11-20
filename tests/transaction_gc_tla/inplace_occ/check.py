#!/usr/bin/env python3
"""Run exhaustive TLC checks of InPlaceOcc; negative controls and witnesses must
violate their named invariant. Results go to evidence/ (logs and checks.json)."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
JAR = Path(os.environ.get('TLA_JAR', str(Path.home() / '.local/lib/tla2tools.jar')))
SPEC = 'InPlaceOcc'
WORKERS = os.environ.get('TLC_WORKERS', '16')
# case -> invariant TLC must report violated (None: every invariant must hold)
CASES = {
    'safe_undo': None,
    'safe_redo': None,
    'safe_undo_mvcc': None,
    'safe_redo_mvcc': None,
    'bad_unvalidated_undo': 'NoTornRead',
    'bad_unvalidated_redo': 'NoTornRead',
    'bad_no_recheck_undo': 'NoTornRead',
    'bad_no_recheck_redo': 'NoTornRead',
    'bad_read_pending_undo': 'NoTornRead',
    'bad_read_pending_redo': 'ReadsCommitted',
    'bad_register_after_write': 'NoTornRead',
    'bad_version_after_read_undo': 'Serializable',
    'bad_version_after_read_redo': 'Serializable',
    'bad_bump_after_release_undo': 'Serializable',
    'bad_bump_after_release_redo': 'Serializable',
    'bad_no_write_latch_undo': 'Serializable',
    'bad_no_write_latch_redo': 'Serializable',
    'bad_no_write_latch_undo_mvcc': 'NoTornRead',
    'bad_no_write_latch_undo_mvcc_r10': 'StampOrder',
    'bad_no_write_latch_redo_mvcc': 'Serializable',
    'bad_no_write_latch_redo_mvcc_r10': 'StampOrder',
    'bad_install_ungated_redo_mvcc': 'ReadsCommitted',
    'witness_retry_undo': 'NoRetry',
    'witness_retry_redo': 'NoRetry',
    'witness_pending_bypass_undo': 'NoPendingBypass',
    'witness_undo_failure': 'NoUndoFailure',
    'witness_mvcc_two_commits_undo': 'NoTwoCommits',
    'witness_mvcc_two_commits_redo': 'NoTwoCommits',
    'witness_mvcc_old_snapshot_read_undo': 'NoOldSnapshotRead',
    'witness_mvcc_old_snapshot_read_redo': 'NoOldSnapshotRead',
    'witness_redo_mvcc_install': 'NoHomeWrite',
}

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def main():
    evidence = HERE / 'evidence'
    evidence.mkdir(exist_ok=True)
    results = []
    for case, invariant in CASES.items():
        with tempfile.TemporaryDirectory(prefix='inplace-occ-tlc-') as tmp:
            cmd = ['java', '-XX:+UseParallelGC', '-Xmx16g', '-cp', str(JAR), 'tlc2.TLC',
                   '-workers', WORKERS, '-metadir', tmp, '-config', case + '.cfg', SPEC + '.tla']
            run = subprocess.run(cmd, cwd=HERE, text=True, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, timeout=3600)
        (evidence / (case + '.log')).write_text(run.stdout)
        counts = re.search(r'([\d,]+) states generated, ([\d,]+) distinct states found, ([\d,]+) states left on queue', run.stdout)
        expected = (run.returncode == 0 and 'No error has been found' in run.stdout) if invariant is None else (
            run.returncode == 12 and f'Invariant {invariant} is violated' in run.stdout)
        trace = len(re.findall(r'^State \d+:', run.stdout, re.M))
        results.append({'case': case, 'expected_invariant': invariant, 'exit_code': run.returncode,
                        'passed': expected, 'trace_states': trace or None,
                        'counts': dict(zip(['generated', 'distinct', 'queued'],
                                           [int(v.replace(',', '')) for v in counts.groups()])) if counts else None})
        print(json.dumps(results[-1]), flush=True)
        if not expected:
            print(run.stdout[-5000:], flush=True)
    sources = [HERE / (SPEC + '.tla'), HERE / 'check.py', HERE / 'README.md', *sorted(HERE.glob('*.cfg'))]
    report = {'java': subprocess.run(['java', '-version'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
              text=True).stdout, 'jar': str(JAR), 'jar_sha256': sha(JAR),
              'source_sha256': {p.name: sha(p) for p in sources}, 'results': results}
    (evidence / 'checks.json').write_text(json.dumps(report, indent=2) + '\n')
    return 0 if all(r['passed'] for r in results) else 1

if __name__ == '__main__':
    raise SystemExit(main())
