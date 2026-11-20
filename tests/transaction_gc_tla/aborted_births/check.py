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
SPEC = 'AbortedBirths'
WORKERS = os.environ.get('TLC_WORKERS', 'auto')
HEAP = os.environ.get('TLC_HEAP', '12g')
# case -> invariant TLC must report violated (None: the case must pass)
CASES = {
    'safe_zero': None,
    'bad_keep_aborted_tail_zero': 'NoRefusal',
    'bad_recovery_keeps_orphans_zero': 'RecoveryNeverFails',
    'bad_lonely_orphan_kept_zero': 'RegistryHoldsNoAbortedBirth',
    'bad_pre_b_zero': 'RecoveryNeverFails',
    'bad_drop_lonely_roots_zero': 'CommittedNeverDropped',
    'bad_read_registry_tail_zero': 'SnapshotNeverReadsAborted',
    'witness_repromote_commit_zero': 'NoRepromoteCommit',
    'witness_orphan_reclaim_zero': 'NoOrphanReclaim',
    'witness_commit_after_drop_zero': 'NoCommitAfterDrop',
    'witness_lonely_orphan_dropped_zero': 'NoLonelyOrphanDropped',
    'safe_undo': None,
    'bad_keep_aborted_tail_undo': 'NoRefusal',
    'bad_recovery_keeps_orphans_undo': 'RecoveryNeverFails',
    'bad_lonely_orphan_kept_undo': 'RegistryHoldsNoAbortedBirth',
    'bad_pre_b_undo': 'RecoveryNeverFails',
    'bad_drop_lonely_roots_undo': 'CommittedNeverDropped',
    'bad_read_registry_tail_undo': 'SnapshotNeverReadsAborted',
    'witness_repromote_commit_undo': 'NoRepromoteCommit',
    'witness_orphan_reclaim_undo': 'NoOrphanReclaim',
    'witness_commit_after_drop_undo': 'NoCommitAfterDrop',
    'witness_lonely_orphan_dropped_undo': 'NoLonelyOrphanDropped',
    'safe_redo': None,
    'bad_keep_aborted_tail_redo': 'NoRefusal',
    'bad_recovery_keeps_orphans_redo': 'RecoveryNeverFails',
    'bad_lonely_orphan_kept_redo': 'RegistryHoldsNoAbortedBirth',
    'bad_pre_b_redo': 'RecoveryNeverFails',
    'bad_drop_lonely_roots_redo': 'CommittedNeverDropped',
    'bad_read_registry_tail_redo': 'SnapshotNeverReadsAborted',
    'witness_repromote_commit_redo': 'NoRepromoteCommit',
    'witness_orphan_reclaim_redo': 'NoOrphanReclaim',
    'witness_commit_after_drop_redo': 'NoCommitAfterDrop',
    'witness_lonely_orphan_dropped_redo': 'NoLonelyOrphanDropped',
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
        with tempfile.TemporaryDirectory(prefix='aborted-births-tlc-') as tmp:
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
